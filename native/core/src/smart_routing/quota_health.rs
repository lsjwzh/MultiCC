use super::*;

/// How old a reading must be before the table calls it old. The freshness window
/// the verdict uses is five minutes, and plans are re-read every ten or so:
/// at five minutes nearly every reading would carry an "old" mark and say
/// nothing. Usage only moves one way, so a reading from some minutes ago is
/// still what the line has; half an hour is where "at most this much" starts
/// being the honest wording.
pub(super) const AGED_READING_MS: f64 = 30.0 * 60_000.0;

/// One quota window of a reading.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaWindow {
    /// `5h` / `周` / `月`, or the name the reading gave the window.
    pub label: String,
    pub used_percent: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_ms: Option<f64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaHealth {
    pub usable: bool,
    pub state: String,
    pub reason: String,
    pub measured: bool,
    pub used_percent: Option<f64>,
    pub effective_remaining_pct: Option<f64>,
    /// 0.0（非常宽裕）..= 1.0（极度紧缺）
    pub pressure: f64,
    /// 快过期且余量充裕的订阅窗口鼓励消耗加分（0.0..=7.0）
    pub use_it_or_lose_it_bonus: f64,
    pub is_subscription: bool,
    /// How the line is charged.
    #[serde(default)]
    pub billing: Billing,
    /// The windows behind `used_percent`, shortest first.
    #[serde(default)]
    pub windows: Vec<QuotaWindow>,
    /// Money left, on a line charged per token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub balance: Option<Balance>,
    /// When the reading was taken.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetched_at_ms: Option<f64>,
    /// The reading is older than the freshness window: usage has had time to grow.
    #[serde(default)]
    pub stale: bool,
}

pub(super) fn estimate_window_duration_ms(window: &Value, remaining_ms: f64) -> f64 {
    let label = window
        .get("window")
        .or_else(|| window.get("period"))
        .or_else(|| window.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    if label.contains("5h") || label.contains("5小时") || label.contains("session") {
        return 5.0 * 3_600_000.0;
    }
    if label.contains("1wk")
        || label.contains("week")
        || label.contains("7d")
        || label.contains("周")
    {
        return 7.0 * 24.0 * 3_600_000.0;
    }
    if label.contains("1m")
        || label.contains("month")
        || label.contains("30d")
        || label.contains("月")
    {
        return 30.0 * 24.0 * 3_600_000.0;
    }
    if let Some(dur) = window
        .get("durationMs")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0)
    {
        return dur;
    }
    // 未声明周期时按剩余重置时间推断合理量级
    if remaining_ms <= 5.5 * 3_600_000.0 {
        5.0 * 3_600_000.0
    } else if remaining_ms <= 7.5 * 24.0 * 3_600_000.0 {
        7.0 * 24.0 * 3_600_000.0
    } else {
        30.0 * 24.0 * 3_600_000.0
    }
}

/// The short name a reading's window goes by in the candidate table: `5h`,
/// `周` or `月` for a periodic window. A window the reading did not name is
/// placed by its length when it has a reset time, and keeps no name otherwise
/// (a running total has no period to infer one from).
fn window_label(window: &Value, duration_ms: f64, has_reset: bool) -> String {
    let hint = ["window", "period", "name", "label"]
        .iter()
        .find_map(|key| window.get(*key).and_then(Value::as_str))
        .unwrap_or("")
        .trim()
        .to_string();
    let lower = hint.to_ascii_lowercase();
    let hour = 3_600_000.0;
    let by_length = || {
        if duration_ms <= 5.5 * hour {
            "5h"
        } else if duration_ms <= 7.5 * 24.0 * hour {
            "周"
        } else {
            "月"
        }
    };
    let named = [
        (["5h", "session", "rolling", "小时"].as_slice(), "5h"),
        (["1wk", "week", "7d", "周", "天"].as_slice(), "周"),
        (["1m", "month", "30d", "月"].as_slice(), "月"),
    ]
    .into_iter()
    .find(|(needles, _)| needles.iter().any(|needle| lower.contains(needle)))
    .map(|(_, name)| name)
    .unwrap_or_else(|| {
        if has_reset {
            by_length()
        } else {
            hint.as_str()
        }
    });
    named.to_string()
}

/// 将模型映射到 Agy 额度分组（`Gemini Models` vs `Claude and GPT models`）。
pub fn agy_bucket_for_model(model: &str) -> &'static str {
    let lower = model.trim().to_ascii_lowercase();
    if lower.contains("gemini") {
        "gemini"
    } else {
        "claude_gpt"
    }
}

pub(super) fn bucket_matches_group(bucket: &str, group_name: &str) -> bool {
    let g = group_name.to_ascii_lowercase();
    match bucket {
        "gemini" => g.contains("gemini"),
        "claude_gpt" => g.contains("claude") || g.contains("gpt"),
        _ => true,
    }
}

fn parse_bucket_reset_ms(bucket: &Value) -> Option<f64> {
    bucket
        .get("resetMs")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0)
        .or_else(|| {
            bucket
                .get("reset_time")
                .and_then(Value::as_str)
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| dt.timestamp_millis() as f64)
                .filter(|v| v.is_finite() && *v > 0.0)
        })
}

/// 当 AGY 候选未固定具体模型（`autoModel: true`）时，只有 `summary.groups` 中每个
/// 有效分组都至少存在一个活跃耗尽窗口时，才判定整条 AGY 线路耗尽；只要仍有任一分组
/// 可用（或已过重置时间），就不应提前排除整条线路。
pub fn agy_all_buckets_exhausted(limit_entry: &Value, now_ms: f64, stale_after_ms: f64) -> bool {
    let Some(groups) = limit_entry
        .pointer("/summary/groups")
        .and_then(Value::as_array)
    else {
        return false;
    };
    let fetched_at = limit_entry
        .get("fetchedAt")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite());
    let stale = fetched_at.is_none_or(|ts| (now_ms - ts) > stale_after_ms);
    let mut seen_valid_group = false;
    let mut any_usable_group = false;
    for group in groups {
        let Some(buckets) = group.get("buckets").and_then(Value::as_array) else {
            continue;
        };
        let mut group_has_valid_bucket = false;
        let mut group_exhausted = false;
        for bucket in buckets {
            let Some(rem) = bucket.get("remaining_fraction").and_then(Value::as_f64) else {
                continue;
            };
            if !(0.0..=1.0).contains(&rem) {
                continue;
            }
            group_has_valid_bucket = true;
            let reset_ms = parse_bucket_reset_ms(bucket);
            if let Some(reset) = reset_ms {
                if reset <= now_ms {
                    continue;
                }
            } else if stale {
                continue;
            }
            if ((1.0 - rem) * 100.0).clamp(0.0, 100.0) >= 100.0 {
                group_exhausted = true;
            }
        }
        if group_has_valid_bucket {
            seen_valid_group = true;
            if !group_exhausted {
                any_usable_group = true;
            }
        }
    }
    seen_valid_group && !any_usable_group
}

/// One window as the reading gives it.
struct Reading {
    used: f64,
    reset_ms: Option<f64>,
    duration_ms: f64,
    label: String,
}

/// 统一评估单条线路（可带 Agy 分组桶与并发在途数）的时间感知额度健康度。
#[allow(clippy::too_many_arguments)]
pub fn evaluate_quota_health(
    limit_entry: Option<&Value>,
    now_ms: f64,
    stale_after_ms: f64,
    model: Option<&str>,
    cli: &str,
    is_official: bool,
    in_flight_turns: usize,
    guard_blocked_reason: Option<&str>,
) -> QuotaHealth {
    // AGY (Antigravity) 无论本地账号还是远程共享账号，本质都是订阅配额桶，不是按量计费 API。
    let is_agy = matches!(cli, "agy" | "agy_account_only");
    let is_subscription_line = is_official || is_agy;
    let fetched_at_ms = limit_entry
        .and_then(|entry| entry.get("fetchedAt"))
        .and_then(Value::as_f64)
        .filter(|ts| ts.is_finite() && *ts > 0.0);
    let mut health = QuotaHealth {
        usable: true,
        state: "unknown".to_string(),
        reason: "limit_unknown".to_string(),
        measured: false,
        used_percent: None,
        effective_remaining_pct: None,
        pressure: 0.0,
        use_it_or_lose_it_bonus: 0.0,
        is_subscription: is_subscription_line,
        billing: billing_without_id(is_agy, is_official, limit_entry),
        windows: Vec::new(),
        balance: None,
        fetched_at_ms,
        stale: false,
    };

    if let Some(reason) = guard_blocked_reason {
        health.usable = false;
        health.state = "exhausted".to_string();
        health.reason = reason.to_string();
        health.measured = true;
        health.used_percent = Some(100.0);
        health.effective_remaining_pct = Some(0.0);
        health.pressure = 1.0;
        return health;
    }

    // 复用既有权威 limit_state 判断冷却/吊销/过期/耗尽
    let probe = json!({
        "entry": limit_entry.cloned().unwrap_or(Value::Null),
        "now": now_ms,
        "staleAfterMs": stale_after_ms,
        "model": model,
    });
    let verdict: Value = auto_provider_policy::limit_state(&probe.to_string())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(
            || json!({ "state": "unknown", "reason": "limit_unknown", "usedPercent": null }),
        );

    health.state = verdict["state"].as_str().unwrap_or("unknown").to_string();
    health.reason = verdict["reason"]
        .as_str()
        .unwrap_or("limit_unknown")
        .to_string();
    let reading_stale = health.state == "stale";
    health.stale =
        reading_stale && fetched_at_ms.is_none_or(|fetched| now_ms - fetched > AGED_READING_MS);

    if health.state == "exhausted" {
        health.usable = false;
        health.measured = true;
        health.used_percent = verdict["usedPercent"].as_f64().or(Some(100.0));
        health.effective_remaining_pct = Some(0.0);
        health.pressure = 1.0;
        return health;
    }

    let summary = limit_entry
        .and_then(|e| e.get("summary"))
        .and_then(Value::as_object);
    let inflight_virtual_used = (in_flight_turns.min(8) as f64) * 4.0;
    // A window with no reset time only counts while the reading is fresh: no
    // reset retires it, so nothing else would ever make it go away.
    let trust_resetless = !reading_stale;

    // 收集所有有效窗口（含 Agy 按模型分组桶）
    let mut windows: Vec<Reading> = Vec::new();
    let mut has_subscription_window = is_subscription_line;

    if let Some(summary) = summary {
        // 1) Agy 分组配额（`summary.groups: [{ name, buckets: [{ remaining_fraction, reset_time, window }] }]`）
        if cli == "agy" {
            if let Some(groups) = summary.get("groups").and_then(Value::as_array) {
                let target_bucket = model.map(agy_bucket_for_model).unwrap_or("gemini");
                for group in groups {
                    let gname = group.get("name").and_then(Value::as_str).unwrap_or("");
                    if !bucket_matches_group(target_bucket, gname) {
                        continue;
                    }
                    let group_label = if gname.to_ascii_lowercase().contains("gemini") {
                        "Gemini "
                    } else {
                        "Claude/GPT "
                    };
                    if let Some(buckets) = group.get("buckets").and_then(Value::as_array) {
                        for b in buckets {
                            let Some(rem) = b.get("remaining_fraction").and_then(Value::as_f64)
                            else {
                                continue;
                            };
                            if !(0.0..=1.0).contains(&rem) {
                                continue;
                            }
                            let reset_ms = parse_bucket_reset_ms(b);
                            if let Some(reset) = reset_ms {
                                if reset <= now_ms {
                                    continue;
                                }
                            } else if !trust_resetless {
                                continue;
                            }
                            let used_pct = ((1.0 - rem) * 100.0).clamp(0.0, 100.0);
                            let rem_ms = reset_ms
                                .map(|r| (r - now_ms).max(60_000.0))
                                .unwrap_or(5.0 * 3_600_000.0);
                            let dur = estimate_window_duration_ms(b, rem_ms);
                            windows.push(Reading {
                                used: used_pct,
                                reset_ms,
                                duration_ms: dur,
                                label: format!(
                                    "{group_label}{}",
                                    window_label(b, dur, reset_ms.is_some())
                                ),
                            });
                            has_subscription_window = true;
                        }
                    }
                }
            }
        }

        // 2) 通用多窗口结构 `summary.windows`
        if let Some(list) = summary.get("windows").and_then(Value::as_array) {
            for win in list {
                let Some(used) = win
                    .get("usedPercent")
                    .and_then(Value::as_f64)
                    .filter(|v| v.is_finite())
                else {
                    continue;
                };
                let reset_ms = win
                    .get("resetMs")
                    .and_then(Value::as_f64)
                    .filter(|v| v.is_finite() && *v > 0.0);
                match reset_ms {
                    Some(reset) if reset <= now_ms => continue,
                    None if !trust_resetless => continue,
                    _ => {}
                }
                let rem_ms = reset_ms
                    .map(|r| (r - now_ms).max(60_000.0))
                    .unwrap_or(5.0 * 3_600_000.0);
                let dur = estimate_window_duration_ms(win, rem_ms);
                windows.push(Reading {
                    used: used.clamp(0.0, 100.0),
                    reset_ms,
                    duration_ms: dur,
                    label: window_label(win, dur, reset_ms.is_some()),
                });
                has_subscription_window = true;
            }
        }

        // 3) 单窗口汇总 `summary.usedPercentage`
        if windows.is_empty() {
            let single = Value::Object(summary.clone());
            if let Some(used) = single
                .get("usedPercentage")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite())
            {
                let reset_ms = single
                    .get("resetsAtMs")
                    .and_then(Value::as_f64)
                    .filter(|v| v.is_finite() && *v > 0.0);
                match reset_ms {
                    Some(reset) if reset <= now_ms => {}
                    None if !trust_resetless => {}
                    _ => {
                        let rem_ms = reset_ms
                            .map(|r| (r - now_ms).max(60_000.0))
                            .unwrap_or(5.0 * 3_600_000.0);
                        let dur = estimate_window_duration_ms(&single, rem_ms);
                        windows.push(Reading {
                            used: used.clamp(0.0, 100.0),
                            reset_ms,
                            duration_ms: dur,
                            label: window_label(&single, dur, reset_ms.is_some()),
                        });
                        has_subscription_window = true;
                    }
                }
            }
        }
    }

    let list_windows = |windows: &[Reading]| -> Vec<QuotaWindow> {
        let mut listed: Vec<QuotaWindow> = windows
            .iter()
            .map(|w| QuotaWindow {
                label: w.label.clone(),
                used_percent: (w.used * 10.0).round() / 10.0,
                reset_ms: w.reset_ms,
            })
            .collect();
        listed.sort_by(|a, b| a.label.cmp(&b.label));
        listed
    };

    // 检查 Agy 分组桶是否独立耗尽（即便其他桶还有余量）
    if windows
        .iter()
        .any(|w| w.used >= 100.0 && w.reset_ms.is_none_or(|r| r > now_ms))
    {
        health.usable = false;
        health.state = "exhausted".to_string();
        health.reason = "bucket_window_exhausted".to_string();
        health.measured = true;
        health.used_percent = Some(100.0);
        health.effective_remaining_pct = Some(0.0);
        health.pressure = 1.0;
        health.is_subscription = has_subscription_window;
        health.windows = list_windows(&windows);
        return health;
    }

    if !windows.is_empty() {
        let mut max_pressure: f64 = 0.0;
        let mut worst_used: f64 = 0.0;
        let mut best_expiring_bonus: f64 = 0.0;

        for reading in &windows {
            let eff_used = (reading.used + inflight_virtual_used).clamp(0.0, 99.5);
            worst_used = worst_used.max(eff_used);
            let rem_ratio = (100.0 - eff_used) / 100.0;
            let time_left_ratio = reading
                .reset_ms
                .map(|r| ((r - now_ms).max(0.0) / reading.duration_ms).clamp(0.01, 1.0))
                .unwrap_or(0.5);

            // 时间感知压力：同样剩余 25%，距重置仅 10% 时间（快重置）不紧；距重置还有 70% 时间（如 7d 才过 2 天）很紧
            let base_pressure = if eff_used >= 95.0 {
                0.95
            } else if eff_used >= 85.0 {
                0.65 + (eff_used - 85.0) * 0.025
            } else if eff_used >= 70.0 {
                0.35 + (eff_used - 70.0) * 0.02
            } else {
                eff_used / 220.0
            };

            let time_factor = if time_left_ratio <= 0.12 && rem_ratio >= 0.15 {
                0.45 // 马上重置，压力大幅缓解
            } else if time_left_ratio >= 0.55 && rem_ratio < 0.35 {
                1.30 // 窗口还剩大半时间但余量告急，加重保护
            } else {
                1.0
            };

            let win_pressure = (base_pressure * time_factor).clamp(0.0, 0.98);
            max_pressure = max_pressure.max(win_pressure);

            // 快过期且余量明显高于剩余时间比例的订阅窗口，给予主动消耗加分
            if time_left_ratio <= 0.25 && rem_ratio >= 0.20 && (rem_ratio / time_left_ratio) >= 1.6
            {
                let bonus = ((rem_ratio / time_left_ratio - 1.4) * 3.0).clamp(0.0, 6.5);
                best_expiring_bonus = best_expiring_bonus.max(bonus);
            }
        }

        // 若多窗口中有任一长窗口处于高压（>=0.65），压制快过期加分以免把周限额烧干
        if max_pressure >= 0.65 {
            best_expiring_bonus = 0.0;
        }

        health.measured = true;
        health.used_percent = Some(worst_used);
        health.effective_remaining_pct = Some((100.0 - worst_used).max(0.0));
        health.pressure = max_pressure;
        health.use_it_or_lose_it_bonus = best_expiring_bonus;
        health.is_subscription = has_subscription_window;
        health.windows = list_windows(&windows);
        return health;
    }

    // 4) 余额型中转站（summary.available / summary.total）
    if let Some(balance) = summary.and_then(summary_balance) {
        let avail = balance.amount;
        let pressure = if avail <= 0.5 {
            0.90
        } else if avail <= 2.0 {
            0.65
        } else if avail <= 8.0 {
            0.35
        } else {
            0.15
        };
        // A numeric `available` sits under a `total` cap, so it also reads as a
        // percentage. The boolean shape puts the balance itself in `total`.
        let used_pct = match summary.and_then(|s| s.get("available")) {
            Some(Value::Number(_)) => {
                let total = summary
                    .and_then(|s| s.get("total"))
                    .and_then(Value::as_f64)
                    .filter(|t| t.is_finite() && *t > 0.0);
                total.map(|t: f64| ((1.0 - avail / t) * 100.0).clamp(0.0, 100.0))
            }
            _ => None,
        };
        health.usable = avail > 0.0;
        health.measured = true;
        health.used_percent = used_pct;
        health.effective_remaining_pct = used_pct.map(|u| (100.0 - u).max(0.0));
        health.pressure = pressure;
        health.is_subscription = false;
        health.billing = Billing::PayAsYouGo;
        health.balance = Some(balance);
        return health;
    }

    // 5) 无额度读数（按量或未接入查询的线路）：中性压力，不误杀
    let fallback_used = verdict["usedPercent"].as_f64().filter(|v| v.is_finite());
    if let Some(used) = fallback_used {
        let eff = (used + inflight_virtual_used).clamp(0.0, 99.5);
        health.measured = true;
        health.used_percent = Some(eff);
        health.effective_remaining_pct = Some((100.0 - eff).max(0.0));
        health.pressure = (eff / 100.0).powf(1.6).clamp(0.0, 0.95);
        return health;
    }

    health.pressure = 0.22 + (in_flight_turns.min(6) as f64) * 0.03;
    health
}

/// Health of a candidate's line as a whole, with the billing its id implies.
/// An agy line on automatic model selection draws on several quota buckets,
/// so none of them is held against the line here; [`model_quota_health`]
/// judges each model by its own bucket.
pub(super) fn line_quota_health(
    c: &SmartCandidateInput,
    now_ms: f64,
    stale_after_ms: f64,
) -> QuotaHealth {
    let skip_buckets = c.cli == "agy" && c.auto_model;
    quota_health_of(c, c.model.as_deref(), skip_buckets, now_ms, stale_after_ms)
}

/// Health of one model on a candidate's line, judged by that model's own
/// quota bucket where the lane has more than one.
pub(super) fn model_quota_health(
    c: &SmartCandidateInput,
    model: &str,
    now_ms: f64,
    stale_after_ms: f64,
) -> QuotaHealth {
    quota_health_of(c, Some(model), false, now_ms, stale_after_ms)
}

fn quota_health_of(
    c: &SmartCandidateInput,
    model: Option<&str>,
    skip_buckets: bool,
    now_ms: f64,
    stale_after_ms: f64,
) -> QuotaHealth {
    let cli = if skip_buckets {
        "agy_account_only"
    } else {
        c.cli.as_str()
    };
    let mut health = evaluate_quota_health(
        c.limit_entry.as_ref(),
        now_ms,
        stale_after_ms,
        model,
        cli,
        c.is_official,
        c.in_flight_turns,
        c.guard_blocked_reason.as_deref(),
    );
    health.billing = billing::candidate_billing(c);
    health.is_subscription = match health.billing {
        Billing::Subscription => true,
        Billing::PayAsYouGo => false,
        Billing::Unknown => health.is_subscription,
    };
    health
}

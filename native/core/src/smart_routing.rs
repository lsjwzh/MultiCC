//! 基于「模型智能水平表 + 任务难度评估 + 时间感知额度健康度」的智能路由内核。
//!
//! 统一服务于「预设自动切换」与「全局自动 Provider」，调度原子为
//! `(cli, providerId, model, effort)` 四元组：
//! 1. 零延迟本地任务评估（支持可选外部 L2 分类器融合，失败无缝回退）；
//! 2. 时间加权额度健康度（区分 5h 快重置窗口 vs 7d 紧缺窗口、Agy 模型组桶、中转站余额与并发预留）；
//! 3. 模型 + 推理强度联合打分（额度吃紧优先降强度/切宽裕账号，再降模型，带粘性防抖与跨 CLI 切换惩罚）。
use crate::{auto_provider_policy, cli_capability, intelligence_catalog};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashSet;

pub const DEFAULT_STICKY_HYSTERESIS: f64 = 7.0;
pub const DEFAULT_CROSS_CLI_PENALTY: f64 = 14.0;
const MAX_EXPANDED_MODELS_PER_PROVIDER: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskTier {
    Simple,
    Standard,
    Complex,
    Frontier,
}

impl TaskTier {
    pub fn as_str(self) -> &'static str {
        match self {
            TaskTier::Simple => "simple",
            TaskTier::Standard => "standard",
            TaskTier::Complex => "complex",
            TaskTier::Frontier => "frontier",
        }
    }

    pub fn zh_label(self) -> &'static str {
        match self {
            TaskTier::Simple => "简单",
            TaskTier::Standard => "标准",
            TaskTier::Complex => "复杂",
            TaskTier::Frontier => "高难前沿",
        }
    }

    pub fn required_score(self) -> f64 {
        match self {
            TaskTier::Simple => 62.0,
            TaskTier::Standard => 78.0,
            TaskTier::Complex => 88.0,
            TaskTier::Frontier => 94.0,
        }
    }

    pub fn floor_score(self) -> f64 {
        match self {
            TaskTier::Simple => 50.0,
            TaskTier::Standard => 68.0,
            TaskTier::Complex => 78.0,
            TaskTier::Frontier => 85.0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SmartPreference {
    Quality,
    #[default]
    Balanced,
    QuotaSaver,
}

impl SmartPreference {
    pub fn parse(raw: Option<&str>) -> Self {
        match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("quality") => Self::Quality,
            Some("quota_saver" | "quota-saver" | "saver" | "economy") => Self::QuotaSaver,
            _ => Self::Balanced,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalVerdict {
    pub ok: bool,
    pub tier_index: Option<usize>,
    pub tier_count: Option<usize>,
    pub complexity_score: Option<f64>,
    pub confidence: Option<f64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskEvalInput {
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub context_tokens: u64,
    #[serde(default)]
    pub has_images: bool,
    #[serde(default)]
    pub attachment_count: usize,
    #[serde(default)]
    pub previous_failed: bool,
    #[serde(default)]
    pub turn_count: usize,
    #[serde(default)]
    pub external_verdict: Option<ExternalVerdict>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskDemand {
    pub tier: TaskTier,
    pub complexity: f64,
    pub required_score: f64,
    pub floor_score: f64,
    pub domain: String,
    pub needs_vision: bool,
    pub min_context_tokens: u64,
    pub escalated_by_retry: bool,
    pub effort_hint: Option<String>,
    pub confidence: f64,
    pub source: String,
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| haystack.contains(needle))
}

fn count_matches(haystack: &str, needles: &[&str]) -> usize {
    needles
        .iter()
        .filter(|needle| haystack.contains(*needle))
        .count()
}

/// 本地零延迟 + 可选外部 L2 融合的任务难度与领域评估。
pub fn evaluate_task(input: &TaskEvalInput) -> TaskDemand {
    let raw = input.text.trim();
    let lower = raw.to_ascii_lowercase();
    let char_count = raw.chars().count();
    let line_count = raw.lines().count();
    let code_blocks = raw.matches("```").count() / 2;

    // 领域识别
    let arch_hits = count_matches(
        &lower,
        &[
            "架构",
            "系统设计",
            "方案设计",
            "设计方案",
            "状态机",
            "分布式",
            "协议设计",
            "边界case",
            "边界 case",
            "迁移方案",
            "重构整个",
            "全链路",
            "并发控制",
            "architecture",
            "system design",
            "state machine",
            "distributed",
            "rfc",
            "schema design",
            "migration plan",
            "edge case",
        ],
    );
    let debug_hits = count_matches(
        &lower,
        &[
            "报错",
            "崩溃",
            "死锁",
            "竞态",
            "内存泄漏",
            "排查",
            "根因",
            "调试",
            "闪退",
            "堆栈",
            "异常",
            "panic",
            "segfault",
            "deadlock",
            "race condition",
            "oom",
            "memory leak",
            "stack trace",
            "traceback",
            "typeerror",
            "referenceerror",
            "nullpointer",
            "debug",
            "root cause",
            "bug",
        ],
    );
    let coding_hits = count_matches(
        &lower,
        &[
            "实现",
            "重构",
            "优化",
            "编写",
            "代码",
            "函数",
            "接口",
            "单测",
            "测试",
            "脚本",
            "数据库",
            "sql",
            "rust",
            "typescript",
            "python",
            "flutter",
            "react",
            "api",
            "implement",
            "refactor",
            "optimize",
            "function",
            "endpoint",
            "unit test",
            "patch",
            "diff",
            "module",
            "crate",
        ],
    );
    let quick_hits = count_matches(
        &lower,
        &[
            "翻译",
            "润色",
            "格式化",
            "拼写",
            "重命名",
            "一句话",
            "简短",
            "解释一下",
            "啥意思",
            "translate",
            "typo",
            "format",
            "rename",
            "summarize briefly",
            "tl;dr",
            "hello",
            "hi",
            "你好",
            "在吗",
            "测试一下",
        ],
    );
    let writing_hits = count_matches(
        &lower,
        &[
            "文档",
            "周报",
            "邮件",
            "文章",
            "公告",
            "readme",
            "changelog",
            "prd",
            "报告",
            "documentation",
            "blog",
            "email",
            "report",
        ],
    );

    let domain = if arch_hits > 0 {
        "architecture"
    } else if debug_hits > 0 {
        "debug"
    } else if coding_hits > 0 || code_blocks > 0 {
        "coding"
    } else if quick_hits > 0 && char_count < 160 {
        "quick"
    } else if writing_hits > 0 {
        "writing"
    } else {
        "general"
    };

    // 复杂度打分（0..=100）
    let mut score: f64 = 42.0;

    // 长度与结构
    if char_count <= 24 && code_blocks == 0 && input.attachment_count == 0 {
        score -= 14.0;
    } else if char_count <= 80 && code_blocks == 0 {
        score -= 6.0;
    } else if char_count >= 2500 {
        score += 22.0;
    } else if char_count >= 1000 {
        score += 15.0;
    } else if char_count >= 350 {
        score += 8.0;
    }

    if line_count >= 20 {
        score += 8.0;
    } else if line_count >= 8 {
        score += 4.0;
    }
    if code_blocks >= 2 {
        score += 12.0;
    } else if code_blocks == 1 {
        score += 6.0;
    }
    if input.attachment_count > 0 {
        score += (input.attachment_count.min(4) as f64) * 4.0;
    }
    if input.context_tokens >= 120_000 {
        score += 12.0;
    } else if input.context_tokens >= 40_000 {
        score += 6.0;
    }

    // 意图强信号
    score += (arch_hits.min(3) as f64) * 14.0;
    score += (debug_hits.min(3) as f64) * 9.0;
    score += (coding_hits.min(3) as f64) * 5.0;

    // 高难度短句底线保护（避免短句承载高难任务被误判）
    let frontier_signal = contains_any(
        &lower,
        &[
            "从零设计",
            "完整架构",
            "底层内核",
            "安全审计",
            "并发死锁",
            "形式化",
            "全链路重构",
            "security audit",
            "formal proof",
            "kernel",
            "compiler",
        ],
    );
    let complex_signal = arch_hits > 0
        || contains_any(
            &lower,
            &[
                "重构",
                "根因",
                "性能优化",
                "跨模块",
                "边界",
                "竞态",
                "内存泄漏",
                "排查",
                "refactor",
                "root cause",
                "race condition",
                "memory leak",
                "multi-file",
                "migrate",
                "redesign",
            ],
        );

    if frontier_signal {
        score = score.max(88.0);
    } else if complex_signal {
        score = score.max(72.0);
    } else if quick_hits > 0
        && coding_hits == 0
        && debug_hits == 0
        && code_blocks == 0
        && char_count < 160
    {
        score = score.min(34.0);
    }

    // 显式用户意图提示
    let mut effort_hint: Option<String> = None;
    if contains_any(
        &lower,
        &[
            "深度思考",
            "仔细想想",
            "用最强",
            "全面深入",
            "彻底排查",
            "ultrathink",
            "think hard",
            "deeply",
            "max effort",
        ],
    ) {
        score += 16.0;
        effort_hint = Some("high".to_string());
    } else if contains_any(
        &lower,
        &[
            "简单回答",
            "一句话",
            "快速给个",
            "简短说",
            "briefly",
            "quick answer",
        ],
    ) && !complex_signal
        && !frontier_signal
    {
        score -= 12.0;
        effort_hint = Some("low".to_string());
    }

    // 纠错 / 重试只升不降保护
    let retry_phrase = contains_any(
        &lower,
        &[
            "还是不对",
            "还是不行",
            "没解决",
            "错了",
            "有bug",
            "有 bug",
            "再仔细查",
            "重新排查",
            "still broken",
            "doesn't work",
            "didn't work",
            "not working",
            "still failing",
            "wrong answer",
        ],
    );
    let escalated_by_retry = input.previous_failed || (input.turn_count > 0 && retry_phrase);
    if escalated_by_retry {
        score = (score + 16.0).max(74.0);
        if effort_hint.as_deref() == Some("low") {
            effort_hint = None;
        }
    }

    let mut confidence: f64 =
        if frontier_signal || complex_signal || (quick_hits > 0 && char_count < 120) {
            0.82
        } else if char_count == 0 {
            0.4
        } else {
            0.68
        };
    let mut source = "local".to_string();

    // 可选外部 L2 分类器融合
    if let Some(ext) = input.external_verdict.as_ref().filter(|v| v.ok) {
        let ext_score = if let Some(raw_score) = ext.complexity_score.filter(|s| s.is_finite()) {
            // 兼容 0..1、0..5 或 0..100 的不同分数刻度
            if raw_score <= 1.0 {
                raw_score * 100.0
            } else if raw_score <= 5.0 {
                (raw_score / 5.0) * 100.0
            } else {
                raw_score.clamp(0.0, 100.0)
            }
        } else if let (Some(idx), Some(count)) = (ext.tier_index, ext.tier_count) {
            if count > 1 {
                ((idx as f64) / ((count - 1) as f64)) * 90.0 + 5.0
            } else {
                50.0
            }
        } else {
            score
        };
        let ext_conf = ext
            .confidence
            .filter(|c| c.is_finite())
            .unwrap_or(0.5)
            .clamp(0.0, 1.0);
        if ext_conf < 0.5 {
            // 低置信度保守上浮
            score = score.max(ext_score) + 6.0;
        } else {
            // 高置信度加权融合，但不低于本地强信号底线
            let blended = score * 0.4 + ext_score * 0.6;
            score = if frontier_signal || complex_signal || escalated_by_retry {
                score.max(blended)
            } else {
                blended
            };
            confidence = confidence.max(ext_conf);
        }
        source = "hybrid".to_string();
    }

    let complexity = score.clamp(0.0, 100.0);
    let tier = if complexity >= 86.0 {
        TaskTier::Frontier
    } else if complexity >= 68.0 {
        TaskTier::Complex
    } else if complexity >= 40.0 {
        TaskTier::Standard
    } else {
        TaskTier::Simple
    };

    let min_context_tokens = input.context_tokens.saturating_add((char_count as u64) / 2);

    TaskDemand {
        tier,
        complexity,
        required_score: tier.required_score(),
        floor_score: tier.floor_score(),
        domain: domain.to_string(),
        needs_vision: input.has_images,
        min_context_tokens,
        escalated_by_retry,
        effort_hint,
        confidence,
        source,
    }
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
}

fn estimate_window_duration_ms(window: &Value, remaining_ms: f64) -> f64 {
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

/// 将模型映射到 Agy 额度分组（`Gemini Models` vs `Claude and GPT models`）。
pub fn agy_bucket_for_model(model: &str) -> &'static str {
    let lower = model.trim().to_ascii_lowercase();
    if lower.contains("gemini") {
        "gemini"
    } else {
        "claude_gpt"
    }
}

fn bucket_matches_group(bucket: &str, group_name: &str) -> bool {
    let g = group_name.to_ascii_lowercase();
    match bucket {
        "gemini" => g.contains("gemini"),
        "claude_gpt" => g.contains("claude") || g.contains("gpt"),
        _ => true,
    }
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
    if let Some(reason) = guard_blocked_reason {
        return QuotaHealth {
            usable: false,
            state: "exhausted".to_string(),
            reason: reason.to_string(),
            measured: true,
            used_percent: Some(100.0),
            effective_remaining_pct: Some(0.0),
            pressure: 1.0,
            use_it_or_lose_it_bonus: 0.0,
            is_subscription: is_official,
        };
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

    let state = verdict["state"].as_str().unwrap_or("unknown").to_string();
    let reason = verdict["reason"]
        .as_str()
        .unwrap_or("limit_unknown")
        .to_string();

    if state == "exhausted" {
        return QuotaHealth {
            usable: false,
            state,
            reason,
            measured: true,
            used_percent: verdict["usedPercent"].as_f64().or(Some(100.0)),
            effective_remaining_pct: Some(0.0),
            pressure: 1.0,
            use_it_or_lose_it_bonus: 0.0,
            is_subscription: is_official,
        };
    }

    let summary = limit_entry
        .and_then(|e| e.get("summary"))
        .and_then(Value::as_object);
    let inflight_virtual_used = (in_flight_turns.min(8) as f64) * 4.0;

    // 收集所有有效窗口（含 Agy 按模型分组桶）
    let mut windows: Vec<(f64, Option<f64>, f64)> = Vec::new(); // (used_pct, reset_ms, duration_ms)
    let mut has_subscription_window = is_official;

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
                    if let Some(buckets) = group.get("buckets").and_then(Value::as_array) {
                        for b in buckets {
                            if let Some(rem) = b.get("remaining_fraction").and_then(Value::as_f64) {
                                if !(0.0..=1.0).contains(&rem) {
                                    continue;
                                }
                                let reset_ms =
                                    b.get("resetMs").and_then(Value::as_f64).or_else(|| {
                                        b.get("reset_time")
                                            .and_then(Value::as_str)
                                            .and_then(|s| {
                                                chrono::DateTime::parse_from_rfc3339(s).ok()
                                            })
                                            .map(|dt| dt.timestamp_millis() as f64)
                                    });
                                if let Some(reset) = reset_ms {
                                    if reset > 0.0 && reset <= now_ms {
                                        continue;
                                    }
                                }
                                let used_pct = ((1.0 - rem) * 100.0).clamp(0.0, 100.0);
                                let rem_ms = reset_ms
                                    .map(|r| (r - now_ms).max(60_000.0))
                                    .unwrap_or(5.0 * 3_600_000.0);
                                let dur = estimate_window_duration_ms(b, rem_ms);
                                windows.push((used_pct, reset_ms, dur));
                                has_subscription_window = true;
                            }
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
                if let Some(reset) = reset_ms {
                    if reset <= now_ms {
                        continue;
                    }
                }
                let rem_ms = reset_ms
                    .map(|r| (r - now_ms).max(60_000.0))
                    .unwrap_or(5.0 * 3_600_000.0);
                let dur = estimate_window_duration_ms(win, rem_ms);
                windows.push((used.clamp(0.0, 100.0), reset_ms, dur));
                has_subscription_window = true;
            }
        }

        // 3) 单窗口汇总 `summary.usedPercentage`
        if windows.is_empty() {
            if let Some(used) = summary
                .get("usedPercentage")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite())
            {
                let reset_ms = summary
                    .get("resetsAtMs")
                    .and_then(Value::as_f64)
                    .filter(|v| v.is_finite() && *v > 0.0);
                if reset_ms.is_none_or(|r| r > now_ms) {
                    let rem_ms = reset_ms
                        .map(|r| (r - now_ms).max(60_000.0))
                        .unwrap_or(5.0 * 3_600_000.0);
                    let dur = estimate_window_duration_ms(&Value::Object(summary.clone()), rem_ms);
                    windows.push((used.clamp(0.0, 100.0), reset_ms, dur));
                    has_subscription_window = true;
                }
            }
        }
    }

    // 检查 Agy 分组桶是否独立耗尽（即便其他桶还有余量）
    if windows
        .iter()
        .any(|(used, reset, _)| *used >= 100.0 && reset.is_none_or(|r| r > now_ms))
    {
        return QuotaHealth {
            usable: false,
            state: "exhausted".to_string(),
            reason: "bucket_window_exhausted".to_string(),
            measured: true,
            used_percent: Some(100.0),
            effective_remaining_pct: Some(0.0),
            pressure: 1.0,
            use_it_or_lose_it_bonus: 0.0,
            is_subscription: has_subscription_window,
        };
    }

    if !windows.is_empty() {
        let mut max_pressure: f64 = 0.0;
        let mut worst_used: f64 = 0.0;
        let mut best_expiring_bonus: f64 = 0.0;

        for (raw_used, reset_ms, dur_ms) in &windows {
            let eff_used = (raw_used + inflight_virtual_used).clamp(0.0, 99.5);
            worst_used = worst_used.max(eff_used);
            let rem_ratio = (100.0 - eff_used) / 100.0;
            let time_left_ratio = reset_ms
                .map(|r| ((r - now_ms).max(0.0) / *dur_ms).clamp(0.01, 1.0))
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

        return QuotaHealth {
            usable: true,
            state,
            reason,
            measured: true,
            used_percent: Some(worst_used),
            effective_remaining_pct: Some((100.0 - worst_used).max(0.0)),
            pressure: max_pressure,
            use_it_or_lose_it_bonus: best_expiring_bonus,
            is_subscription: has_subscription_window,
        };
    }

    // 4) 余额型中转站（summary.available / summary.total）
    if let Some(summary) = summary {
        let available = summary
            .get("available")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite());
        let total = summary
            .get("total")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v > 0.0);
        if let Some(avail) = available {
            let pressure = if avail <= 0.5 {
                0.90
            } else if avail <= 2.0 {
                0.65
            } else if avail <= 8.0 {
                0.35
            } else {
                0.15
            };
            let used_pct = total.map(|t| ((1.0 - avail / t) * 100.0).clamp(0.0, 100.0));
            return QuotaHealth {
                usable: avail > 0.0,
                state,
                reason,
                measured: true,
                used_percent: used_pct,
                effective_remaining_pct: used_pct.map(|u| (100.0 - u).max(0.0)),
                pressure,
                use_it_or_lose_it_bonus: 0.0,
                is_subscription: false,
            };
        }
    }

    // 5) 无额度读数（按量或未接入查询的线路）：中性压力，不误杀
    let fallback_used = verdict["usedPercent"].as_f64().filter(|v| v.is_finite());
    if let Some(used) = fallback_used {
        let eff = (used + inflight_virtual_used).clamp(0.0, 99.5);
        let pressure = (eff / 100.0).powf(1.6).clamp(0.0, 0.95);
        return QuotaHealth {
            usable: true,
            state,
            reason,
            measured: true,
            used_percent: Some(eff),
            effective_remaining_pct: Some((100.0 - eff).max(0.0)),
            pressure,
            use_it_or_lose_it_bonus: 0.0,
            is_subscription: is_official,
        };
    }

    QuotaHealth {
        usable: true,
        state,
        reason,
        measured: false,
        used_percent: None,
        effective_remaining_pct: None,
        pressure: 0.22 + (in_flight_turns.min(6) as f64) * 0.03,
        use_it_or_lose_it_bonus: 0.0,
        is_subscription: is_official,
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SmartCandidateInput {
    pub index: usize,
    pub cli: String,
    pub provider_id: String,
    #[serde(default)]
    pub provider_name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub model_options: Vec<String>,
    #[serde(default)]
    pub auto_model: bool,
    /// `None` 或 `Some("auto")` 表示允许智能动态选强度；其他合法字符串表示锁定该强度。
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub priority: i64,
    #[serde(default)]
    pub is_official: bool,
    #[serde(default = "default_true")]
    pub cli_available: bool,
    #[serde(default)]
    pub limit_entry: Option<Value>,
    #[serde(default)]
    pub guard_blocked_reason: Option<String>,
    #[serde(default)]
    pub in_flight_turns: usize,
    #[serde(default)]
    pub claude_workflow: Option<bool>,
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SmartSelectRequest {
    pub home_cli: String,
    pub now_ms: f64,
    #[serde(default = "default_stale_ms")]
    pub stale_after_ms: f64,
    pub task: TaskEvalInput,
    pub candidates: Vec<SmartCandidateInput>,
    #[serde(default)]
    pub attempted_provider_ids: Vec<String>,
    #[serde(default)]
    pub sticky_cli: Option<String>,
    #[serde(default)]
    pub sticky_provider_id: Option<String>,
    #[serde(default = "default_true")]
    pub sticky: bool,
    #[serde(default = "default_true")]
    pub prefer_max_quota: bool,
    #[serde(default = "default_true")]
    pub allow_auto_effort: bool,
    #[serde(default = "default_true")]
    pub allow_cross_cli: bool,
    #[serde(default)]
    pub allow_cross_trust: bool,
    #[serde(default)]
    pub background_active: bool,
    #[serde(default)]
    pub preference: SmartPreference,
    #[serde(default = "default_hysteresis")]
    pub sticky_hysteresis: f64,
    #[serde(default = "default_cross_cli_penalty")]
    pub cross_cli_penalty: f64,
}

fn default_stale_ms() -> f64 {
    5.0 * 60_000.0
}
fn default_hysteresis() -> f64 {
    DEFAULT_STICKY_HYSTERESIS
}
fn default_cross_cli_penalty() -> f64 {
    DEFAULT_CROSS_CLI_PENALTY
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SmartPick {
    pub candidate_index: usize,
    pub cli: String,
    pub provider_id: String,
    pub provider_name: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub claude_workflow: Option<bool>,
    pub effective_intelligence: f64,
    pub effort_cost_multiplier: f64,
    pub utility: f64,
    pub quota_pressure: f64,
    pub remaining_percent: Option<f64>,
    pub matched_model_key: Option<String>,
    pub match_kind: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkippedCandidate {
    pub candidate_index: usize,
    pub cli: String,
    pub provider_id: String,
    pub reason: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SmartSelectResult {
    pub demand: TaskDemand,
    pub chosen: Option<SmartPick>,
    pub alternatives: Vec<SmartPick>,
    pub skipped: Vec<SkippedCandidate>,
    pub reason_summary: String,
}

fn candidate_models(c: &SmartCandidateInput) -> Vec<Option<String>> {
    if !c.auto_model {
        return vec![c.model.clone().filter(|m| !m.trim().is_empty())];
    }
    let mut unique: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    for raw in c.model.iter().chain(c.model_options.iter()) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
            unique.push(trimmed.to_string());
        }
    }
    if unique.is_empty() {
        return vec![None];
    }
    if unique.len() <= MAX_EXPANDED_MODELS_PER_PROVIDER {
        return unique.into_iter().map(Some).collect();
    }
    // 按基准智能分排序后均匀抽样，保证弱/中/强全谱系都被覆盖
    unique.sort_by(|a, b| {
        let sa = intelligence_catalog::effective_score(a, None, None);
        let sb = intelligence_catalog::effective_score(b, None, None);
        sa.partial_cmp(&sb).unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut picked = Vec::with_capacity(MAX_EXPANDED_MODELS_PER_PROVIDER);
    let last = unique.len() - 1;
    for slot in 0..MAX_EXPANDED_MODELS_PER_PROVIDER {
        let at = (slot * last) / (MAX_EXPANDED_MODELS_PER_PROVIDER - 1);
        let model = unique[at].clone();
        if !picked.contains(&model) {
            picked.push(model);
        }
    }
    picked.into_iter().map(Some).collect()
}

fn candidate_efforts(
    c: &SmartCandidateInput,
    model: Option<&str>,
    allow_auto_effort: bool,
) -> Vec<Option<String>> {
    let locked = c
        .effort
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"));

    if let Some(level) = locked {
        // 如果用户锁定了某个合法强度，尊重锁定
        if cli_capability::supports_effort(&c.cli, model.unwrap_or(""), level) {
            return vec![Some(level.to_string())];
        }
        return vec![None];
    }

    if !allow_auto_effort {
        return vec![None];
    }

    let Some(spec) = cli_capability::effort_of(&c.cli) else {
        return vec![None];
    };
    let levels = spec.levels_for_model(model.unwrap_or(""));
    let non_empty: Vec<String> = levels
        .iter()
        .filter(|l| !l.trim().is_empty())
        .cloned()
        .collect();
    if non_empty.is_empty() {
        return vec![None];
    }
    non_empty.into_iter().map(Some).collect()
}

fn preference_weights(pref: SmartPreference) -> (f64, f64, f64) {
    // (过配浪费权重, 额度压力权重, 订阅优先加成)
    match pref {
        SmartPreference::Quality => (0.18, 12.0, 2.0),
        SmartPreference::Balanced => (0.55, 22.0, 3.5),
        SmartPreference::QuotaSaver => (1.05, 34.0, 5.0),
    }
}

/// 智能联合选型主入口：基于智能水平表 + 任务难度 + 额度健康度，选出最优 `(cli, provider, model, effort)`。
pub fn select_best(req: &SmartSelectRequest) -> SmartSelectResult {
    let demand = evaluate_task(&req.task);
    let attempted: HashSet<&str> = req
        .attempted_provider_ids
        .iter()
        .map(String::as_str)
        .collect();
    let mut skipped: Vec<SkippedCandidate> = Vec::new();

    // 若禁止跨信任域且存在明确的粘性/主线路信任域，确定本池允许的信任域
    let pinned_trust_official: Option<bool> = if !req.allow_cross_trust {
        req.sticky_provider_id
            .as_deref()
            .and_then(|sid| {
                req.candidates
                    .iter()
                    .find(|c| c.provider_id == sid && c.enabled)
            })
            .map(|c| c.is_official)
    } else {
        None
    };

    // 先做线路级硬过滤，并统计池中是否存在健康的订阅线路
    let mut eligible: Vec<(&SmartCandidateInput, QuotaHealth)> = Vec::new();
    for c in &req.candidates {
        if !c.enabled {
            skipped.push(SkippedCandidate {
                candidate_index: c.index,
                cli: c.cli.clone(),
                provider_id: c.provider_id.clone(),
                reason: "disabled".to_string(),
            });
            continue;
        }
        if attempted.contains(c.provider_id.as_str()) {
            skipped.push(SkippedCandidate {
                candidate_index: c.index,
                cli: c.cli.clone(),
                provider_id: c.provider_id.clone(),
                reason: "already_attempted".to_string(),
            });
            continue;
        }
        if !c.cli_available {
            skipped.push(SkippedCandidate {
                candidate_index: c.index,
                cli: c.cli.clone(),
                provider_id: c.provider_id.clone(),
                reason: "cli_unavailable".to_string(),
            });
            continue;
        }
        if (!req.allow_cross_cli || req.background_active) && c.cli != req.home_cli {
            skipped.push(SkippedCandidate {
                candidate_index: c.index,
                cli: c.cli.clone(),
                provider_id: c.provider_id.clone(),
                reason: if req.background_active {
                    "background_task_lane_locked".to_string()
                } else {
                    "cross_cli_disabled".to_string()
                },
            });
            continue;
        }
        if let Some(required_official) = pinned_trust_official {
            if c.is_official != required_official {
                skipped.push(SkippedCandidate {
                    candidate_index: c.index,
                    cli: c.cli.clone(),
                    provider_id: c.provider_id.clone(),
                    reason: "cross_trust_blocked".to_string(),
                });
                continue;
            }
        }

        let health = if c.cli == "agy" && c.auto_model {
            // Agy 多模型自动展开时，不同模型分属 Gemini / Claude-GPT 不同配额桶，
            // 线路级先跳过单桶耗尽判定，留到按模型展开时逐桶精确过滤。
            evaluate_quota_health(
                c.limit_entry.as_ref(),
                req.now_ms,
                req.stale_after_ms,
                None,
                "agy_account_only",
                c.is_official,
                c.in_flight_turns,
                c.guard_blocked_reason.as_deref(),
            )
        } else {
            evaluate_quota_health(
                c.limit_entry.as_ref(),
                req.now_ms,
                req.stale_after_ms,
                c.model.as_deref(),
                &c.cli,
                c.is_official,
                c.in_flight_turns,
                c.guard_blocked_reason.as_deref(),
            )
        };
        if !health.usable {
            skipped.push(SkippedCandidate {
                candidate_index: c.index,
                cli: c.cli.clone(),
                provider_id: c.provider_id.clone(),
                reason: health.reason,
            });
            continue;
        }
        eligible.push((c, health));
    }

    let any_healthy_subscription = eligible
        .iter()
        .any(|(_, h)| h.is_subscription && h.measured && h.pressure < 0.60);
    let pool_avg_pressure = if eligible.is_empty() {
        0.0
    } else {
        eligible.iter().map(|(_, h)| h.pressure).sum::<f64>() / (eligible.len() as f64)
    };

    let (waste_weight, base_quota_weight, sub_bonus) = preference_weights(req.preference);
    let quota_weight = if req.prefer_max_quota {
        base_quota_weight
    } else {
        base_quota_weight * 0.35
    };

    let mut scored: Vec<(SmartPick, i64)> = Vec::new();
    for (c, base_health) in &eligible {
        for model_opt in candidate_models(c) {
            let model_str = model_opt.as_deref().unwrap_or("");
            let resolved = intelligence_catalog::resolve_model(model_str);

            // Agy 不同模型可能属于不同配额桶（Gemini vs Claude/GPT），按模型重算额度健康度
            let health = if c.cli == "agy" && model_opt.is_some() {
                let h = evaluate_quota_health(
                    c.limit_entry.as_ref(),
                    req.now_ms,
                    req.stale_after_ms,
                    model_opt.as_deref(),
                    &c.cli,
                    c.is_official,
                    c.in_flight_turns,
                    c.guard_blocked_reason.as_deref(),
                );
                if !h.usable {
                    continue;
                }
                h
            } else {
                base_health.clone()
            };

            // 能力软/硬惩罚（vision 与上下文窗口）
            let mut capability_penalty = 0.0;
            if demand.needs_vision
                && intelligence_catalog::supports_capability(model_str, "vision") == Some(false)
            {
                capability_penalty += 40.0;
            }
            if let Some(ctx_win) = resolved.profile.context_window {
                if demand.min_context_tokens > ctx_win {
                    capability_penalty += 35.0;
                }
            }

            let efforts = candidate_efforts(c, model_opt.as_deref(), req.allow_auto_effort);
            for effort_opt in efforts {
                let eff_score = intelligence_catalog::effective_score(
                    model_str,
                    effort_opt.as_deref(),
                    Some(&demand.domain),
                );
                // 通用能力级别（用于判断是否“杀鸡用牛刀”，避免把轻量模型在 quick 领域的专长分误判为过配）
                let general_score =
                    intelligence_catalog::effective_score(model_str, effort_opt.as_deref(), None);
                let cost_mult =
                    intelligence_catalog::effort_cost_multiplier(model_str, effort_opt.as_deref());
                let rel_cost = resolved.profile.relative_cost.unwrap_or(1.5);
                let total_cost_factor =
                    (cost_mult * (0.65 + rel_cost.ln_1p() * 0.45)).clamp(0.4, 6.0);

                // 1) 智能匹配分
                let mut utility = 100.0 - capability_penalty;
                if eff_score < demand.required_score {
                    let deficit = demand.required_score - eff_score;
                    utility -= deficit * 2.2;
                    if eff_score < demand.floor_score {
                        utility -= 24.0 + (demand.floor_score - eff_score) * 3.0;
                    }
                } else {
                    // 高于需求 6 分以上的通用过配部分，随额度紧张程度、模型成本与强度倍率扣分
                    let overshoot = (general_score - demand.required_score - 6.0).max(0.0);
                    let pressure_amp = 1.0 + pool_avg_pressure * 0.9 + health.pressure * 0.8;
                    utility -=
                        overshoot * waste_weight * pressure_amp * (0.5 + total_cost_factor * 0.4);
                }

                // 显式强度提示微调
                if let Some(hint) = demand.effort_hint.as_deref() {
                    if effort_opt.as_deref() == Some(hint) {
                        utility += 3.0;
                    }
                }

                // 2) 额度健康度分：高压线路 + 高强度倍率产生最大惩罚，自然引导“先降强度再换线路再降模型”
                utility -= health.pressure * quota_weight * (0.55 + cost_mult * 0.45);
                // 按量/无读数线路在有健康订阅线路时轻微让位，避免订阅额度闲置
                if !health.is_subscription && !health.measured && any_healthy_subscription {
                    utility -= sub_bonus;
                }
                // 快过期订阅窗口鼓励消耗
                if health.use_it_or_lose_it_bonus > 0.0 && eff_score >= demand.floor_score {
                    utility += health.use_it_or_lose_it_bonus;
                }
                // 成本微偏置（省额度模式下更明显）
                if req.preference == SmartPreference::QuotaSaver {
                    utility -= total_cost_factor * 2.2;
                } else if req.preference == SmartPreference::Balanced {
                    utility -= total_cost_factor * 0.8;
                }

                // 3) 粘性防抖 & 跨 CLI 切换成本
                let is_sticky_provider = req.sticky
                    && req.sticky_provider_id.as_deref() == Some(c.provider_id.as_str())
                    && req
                        .sticky_cli
                        .as_deref()
                        .is_none_or(|sc| sc == c.cli.as_str());
                if is_sticky_provider && health.pressure < 0.72 {
                    utility += req.sticky_hysteresis;
                }
                if c.cli != req.home_cli {
                    utility -= req.cross_cli_penalty;
                }

                // 4) 用户原始优先级微弱平局打破
                utility -= (c.priority.clamp(0, 100) as f64) * 0.05;

                scored.push((
                    SmartPick {
                        candidate_index: c.index,
                        cli: c.cli.clone(),
                        provider_id: c.provider_id.clone(),
                        provider_name: if c.provider_name.is_empty() {
                            c.provider_id.clone()
                        } else {
                            c.provider_name.clone()
                        },
                        model: model_opt.clone(),
                        effort: effort_opt,
                        claude_workflow: c.claude_workflow,
                        effective_intelligence: (eff_score * 10.0).round() / 10.0,
                        effort_cost_multiplier: (cost_mult * 100.0).round() / 100.0,
                        utility: (utility * 100.0).round() / 100.0,
                        quota_pressure: (health.pressure * 100.0).round() / 100.0,
                        remaining_percent: health.effective_remaining_pct.map(|v| v.round()),
                        matched_model_key: resolved.matched_key.clone(),
                        match_kind: resolved.match_kind.to_string(),
                    },
                    c.priority,
                ));
            }
        }
    }

    scored.sort_by(|(a, pa), (b, pb)| {
        b.utility
            .partial_cmp(&a.utility)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| pa.cmp(pb))
            .then_with(|| a.candidate_index.cmp(&b.candidate_index))
    });

    let chosen = scored.first().map(|(p, _)| p.clone());
    let alternatives: Vec<SmartPick> = scored.into_iter().skip(1).take(4).map(|(p, _)| p).collect();

    let reason_summary = match &chosen {
        Some(pick) => {
            let model_label = pick.model.as_deref().unwrap_or("默认模型");
            let effort_part = pick
                .effort
                .as_deref()
                .map(|e| format!("（强度 {e}）"))
                .unwrap_or_default();
            let quota_part = match pick.remaining_percent {
                Some(rem) => format!(" · 额度余量 {rem:.0}%"),
                None => String::new(),
            };
            format!(
                "{}任务（需≥{:.0}分）→ {} / {}{}（智能 {:.0} 分{}）",
                demand.tier.zh_label(),
                demand.required_score,
                pick.provider_name,
                model_label,
                effort_part,
                pick.effective_intelligence,
                quota_part,
            )
        }
        None => "当前候选池中没有可用的线路（全部已耗尽、冷却或受限）".to_string(),
    };

    SmartSelectResult {
        demand,
        chosen,
        alternatives,
        skipped,
        reason_summary,
    }
}

/// JSON 入口，供 gateway / addon 跨边界调用。
pub fn select_best_json(input: &str) -> Result<String, String> {
    let request: SmartSelectRequest = crate::json_lenient::from_str(input)
        .map_err(|e| format!("invalid_smart_select_request: {e}"))?;
    let result = select_best(&request);
    serde_json::to_string(&result).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_req(text: &str, candidates: Vec<SmartCandidateInput>) -> SmartSelectRequest {
        SmartSelectRequest {
            home_cli: "claude".to_string(),
            now_ms: 1_700_000_000_000.0,
            stale_after_ms: 300_000.0,
            task: TaskEvalInput {
                text: text.to_string(),
                ..Default::default()
            },
            candidates,
            attempted_provider_ids: vec![],
            sticky_cli: None,
            sticky_provider_id: None,
            sticky: true,
            prefer_max_quota: true,
            allow_auto_effort: true,
            allow_cross_cli: true,
            allow_cross_trust: true,
            background_active: false,
            preference: SmartPreference::Balanced,
            sticky_hysteresis: DEFAULT_STICKY_HYSTERESIS,
            cross_cli_penalty: DEFAULT_CROSS_CLI_PENALTY,
        }
    }

    fn mk_candidate(
        index: usize,
        cli: &str,
        id: &str,
        model: &str,
        used_pct: Option<f64>,
        reset_offset_ms: Option<f64>,
    ) -> SmartCandidateInput {
        let now = 1_700_000_000_000.0;
        let limit_entry = used_pct.map(|u| {
            let reset = reset_offset_ms
                .map(|off| now + off)
                .unwrap_or(now + 3.0 * 3_600_000.0);
            json!({
                "fetchedAt": now - 10_000.0,
                "status": "ok",
                "summary": {
                    "windows": [{ "window": "5h", "usedPercent": u, "resetMs": reset }]
                }
            })
        });
        SmartCandidateInput {
            index,
            cli: cli.to_string(),
            provider_id: id.to_string(),
            provider_name: id.to_string(),
            enabled: true,
            model: Some(model.to_string()),
            model_options: vec![],
            auto_model: false,
            effort: None,
            priority: (index as i64) + 1,
            is_official: true,
            cli_available: true,
            limit_entry,
            guard_blocked_reason: None,
            in_flight_turns: 0,
            claude_workflow: None,
        }
    }

    #[test]
    fn simple_task_picks_lightweight_model_or_low_effort_while_complex_picks_strong() {
        let c_haiku = mk_candidate(0, "claude", "p-haiku", "claude-haiku-4-5", Some(10.0), None);
        let c_opus = mk_candidate(1, "claude", "p-opus", "claude-opus-4-6", Some(10.0), None);

        let simple = select_best(&base_req(
            "帮我翻译一下 Hello World",
            vec![c_haiku.clone(), c_opus.clone()],
        ));
        assert_eq!(simple.demand.tier, TaskTier::Simple);
        assert_eq!(simple.chosen.as_ref().unwrap().provider_id, "p-haiku");

        let complex = select_best(&base_req(
            "请帮我设计整个分布式锁与状态机重构方案，需要分析并发死锁和全部边界 case",
            vec![c_haiku, c_opus],
        ));
        assert!(matches!(
            complex.demand.tier,
            TaskTier::Complex | TaskTier::Frontier
        ));
        let pick = complex.chosen.as_ref().unwrap();
        assert_eq!(pick.provider_id, "p-opus");
        assert!(matches!(
            pick.effort.as_deref(),
            Some("high" | "max" | "medium")
        ));
    }

    #[test]
    fn tight_quota_lowers_effort_before_downgrading_model_or_switches_to_roomier_account() {
        // 两个同型号账号：A 额度吃紧（7d 窗口剩 10% 且还要 5 天重置），B 额度宽裕（剩 85%）
        let now = 1_700_000_000_000.0;
        let mut a = mk_candidate(0, "claude", "acct-a", "claude-opus-4-6", None, None);
        a.limit_entry = Some(json!({
            "fetchedAt": now - 10_000.0,
            "status": "ok",
            "summary": { "windows": [{ "window": "1wk", "usedPercent": 90.0, "resetMs": now + 5.0 * 86_400_000.0 }] }
        }));
        let b = mk_candidate(1, "claude", "acct-b", "claude-opus-4-6", Some(15.0), None);

        let res = select_best(&base_req(
            "重构核心路由模块并分析并发边界",
            vec![a.clone(), b],
        ));
        assert_eq!(res.chosen.as_ref().unwrap().provider_id, "acct-b");

        // 若只有吃紧的 A 账号：复杂任务应避免选耗额最高的 max，降档到 low/medium/high
        let solo = select_best(&base_req("重构核心路由模块并分析并发边界", vec![a]));
        let solo_pick = solo.chosen.as_ref().unwrap();
        assert_ne!(solo_pick.effort.as_deref(), Some("max"));
    }

    #[test]
    fn expiring_window_gets_use_it_or_lose_it_bonus_over_long_window() {
        let now = 1_700_000_000_000.0;
        // A：5h 窗口还有 40% 余量且 20 分钟后就重置 → 鼓励用掉
        let mut a = mk_candidate(0, "claude", "expiring-5h", "claude-sonnet-4-6", None, None);
        a.limit_entry = Some(json!({
            "fetchedAt": now - 10_000.0,
            "status": "ok",
            "summary": { "windows": [{ "window": "5h", "usedPercent": 60.0, "resetMs": now + 20.0 * 60_000.0 }] }
        }));
        // B：7d 窗口剩 35% 但还要 5 天重置 → 应该省着用
        let mut b = mk_candidate(1, "claude", "tight-7d", "claude-sonnet-4-6", None, None);
        b.limit_entry = Some(json!({
            "fetchedAt": now - 10_000.0,
            "status": "ok",
            "summary": { "windows": [{ "window": "1wk", "usedPercent": 65.0, "resetMs": now + 5.0 * 86_400_000.0 }] }
        }));

        let res = select_best(&base_req(
            "帮我写一个 JSON 校验工具函数并补上单测",
            vec![b, a],
        ));
        assert_eq!(res.chosen.as_ref().unwrap().provider_id, "expiring-5h");
    }

    #[test]
    fn retry_escalation_upgrades_short_followup_and_avoids_weak_model() {
        let c_haiku = mk_candidate(0, "claude", "p-haiku", "claude-haiku-4-5", Some(10.0), None);
        let c_sonnet = mk_candidate(
            1,
            "claude",
            "p-sonnet",
            "claude-sonnet-4-6",
            Some(10.0),
            None,
        );
        let mut req = base_req("还是不对，有 bug", vec![c_haiku, c_sonnet]);
        req.task.turn_count = 2;
        let res = select_best(&req);
        assert!(res.demand.escalated_by_retry);
        assert!(matches!(
            res.demand.tier,
            TaskTier::Complex | TaskTier::Frontier
        ));
        assert_eq!(res.chosen.as_ref().unwrap().provider_id, "p-sonnet");
    }

    #[test]
    fn agy_per_bucket_quota_keeps_gemini_available_when_claude_bucket_exhausted() {
        let now = 1_700_000_000_000.0;
        let mut agy = mk_candidate(0, "agy", "agy-native:agy", "claude-opus-5-5", None, None);
        agy.auto_model = true;
        agy.model_options = vec!["claude-opus-5-5".to_string(), "gemini-4-neon".to_string()];
        agy.limit_entry = Some(json!({
            "fetchedAt": now - 5_000.0,
            "status": "ok",
            "summary": {
                "groups": [
                    { "name": "Claude and GPT models", "buckets": [{ "window": "5h", "remaining_fraction": 0.0, "resetMs": now + 3_600_000.0 }] },
                    { "name": "Gemini Models", "buckets": [{ "window": "5h", "remaining_fraction": 0.9, "resetMs": now + 3_600_000.0 }] }
                ]
            }
        }));
        let mut req = base_req("分析复杂架构问题并给出迁移方案", vec![agy]);
        req.home_cli = "agy".to_string();
        let res = select_best(&req);
        let pick = res.chosen.expect("gemini bucket should remain usable");
        assert_eq!(pick.model.as_deref(), Some("gemini-4-neon"));
    }

    #[test]
    fn cross_trust_and_background_lock_are_strictly_enforced() {
        let mut official =
            mk_candidate(0, "claude", "off-1", "claude-sonnet-4-6", Some(10.0), None);
        official.is_official = true;
        let mut relay = mk_candidate(1, "claude", "relay-1", "claude-opus-5-5", Some(5.0), None);
        relay.is_official = false;
        let mut codex = mk_candidate(2, "codex", "codex-1", "gpt-5.4-pro", Some(5.0), None);
        codex.is_official = true;

        let mut req = base_req("从零设计完整架构并排查死锁", vec![official, relay, codex]);
        req.allow_cross_trust = false;
        req.sticky_provider_id = Some("off-1".to_string());
        req.background_active = true;
        let res = select_best(&req);
        assert_eq!(res.chosen.as_ref().unwrap().provider_id, "off-1");
        assert!(res
            .skipped
            .iter()
            .any(|s| s.provider_id == "relay-1" && s.reason == "cross_trust_blocked"));
        assert!(res
            .skipped
            .iter()
            .any(|s| s.provider_id == "codex-1" && s.reason == "background_task_lane_locked"));
    }
}

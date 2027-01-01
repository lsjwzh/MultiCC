use super::*;

pub(super) fn format_auto_route_fallback(payload: &Value) -> String {
    let provider_name = payload["providerName"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or_else(|| payload["providerId"].as_str())
        .unwrap_or("Auto");
    let model = payload["model"].as_str().filter(|s| !s.is_empty());
    let effort = payload["effort"].as_str().filter(|s| !s.is_empty());
    let mut target = match model {
        Some(m) => format!("{provider_name}（{m}）"),
        None => provider_name.to_owned(),
    };
    if let Some(e) = effort {
        target.push_str(&format!(" · {e}"));
    }
    let routing = &payload["routing"];
    let source = routing["source"].as_str().unwrap_or("");
    if source == "smart_cached" {
        return format!("🧭 复用上次智能路由 · {target}");
    }
    if source == "smart_switch" || payload["routePhase"] == "switched" {
        let prev = routing["prevProviderName"]
            .as_str()
            .filter(|s| !s.is_empty());
        let mut line = match prev {
            Some(prev) => format!("🧭 自动切线：{prev} → {target}"),
            None => format!("🧭 自动切线 → {target}"),
        };
        if let Some(code) = routing["reasonCode"].as_str().filter(|s| !s.is_empty()) {
            line.push_str(&format!("（{code}）"));
        }
        return line;
    }
    let tier_label = routing["tierLabel"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or_else(|| routing["tier"].as_str().filter(|s| !s.is_empty()));
    let eval_model = routing["evaluatorModel"].as_str().filter(|s| !s.is_empty());
    let eval_reason = routing["evalReason"].as_str().filter(|s| !s.is_empty());
    let mut head = String::from("🧭 智能路由");
    if let Some(m) = eval_model {
        head.push_str(&format!("（{m}）"));
    }
    if let Some(t) = tier_label {
        head.push_str(&format!("判定为{t}"));
    }
    let mut line = format!("{head} · 选用 {target}");
    if let Some(reason) = eval_reason {
        line.push_str(&format!(" · {reason}"));
    }
    line
}

pub(super) fn collect_provider_secrets(
    provider: &Value,
    env: &Value,
    codex_credential: Option<&Value>,
    claude_official_token: Option<&str>,
    out: &mut Vec<JsString>,
) {
    let config = &provider["settingsConfig"];
    let credential = codex_credential.unwrap_or(&Value::Null);
    out.extend(keys(env));
    out.extend(
        [
            &config["proxyTarget"]["apiKey"],
            &config["auth"]["OPENAI_API_KEY"],
            &config["auth"]["tokens"]["access_token"],
            &credential["accessToken"],
            &credential["accountId"],
        ]
        .into_iter()
        .filter_map(Value::as_str)
        .chain(claude_official_token)
        .filter(|secret| !secret.is_empty())
        .map(JsString::from_rust_str),
    );
}

pub(super) fn subagent_spec(record: &V) -> Option<(String, String)> {
    let sub = record.get("subagent").filter(|v| js::truthy(v))?;
    let obj = js::to_serde(sub);
    let provider_id = obj["providerId"].as_str()?.trim();
    let model = obj["model"].as_str()?.trim();
    if provider_id.is_empty() || model.is_empty() {
        return None;
    }
    Some((provider_id.to_owned(), model.to_owned()))
}

pub(super) fn resolve_claude_subagent_model(env: &Value, model: &str) -> String {
    let key = match model.trim().to_ascii_lowercase().as_str() {
        "opus" => Some("ANTHROPIC_DEFAULT_OPUS_MODEL"),
        "sonnet" => Some("ANTHROPIC_DEFAULT_SONNET_MODEL"),
        "haiku" => Some("ANTHROPIC_DEFAULT_HAIKU_MODEL"),
        "fable" => Some("ANTHROPIC_DEFAULT_FABLE_MODEL"),
        "default" => Some("ANTHROPIC_MODEL"),
        _ => None,
    };
    key.and_then(|k| env[k].as_str().filter(|s| !s.trim().is_empty()))
        .or_else(|| {
            key.and_then(|_| {
                env["ANTHROPIC_MODEL"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
            })
        })
        .unwrap_or(model)
        .to_owned()
}

pub(super) fn raw_auto_selection(record: &V) -> Option<Value> {
    let raw = js::to_serde(record.get("providerSelection")?);
    (raw.get("mode").and_then(Value::as_str) == Some("auto")
        && raw.get("candidates").and_then(Value::as_array).is_some())
    .then_some(raw)
}

pub(super) fn raw_smart_selection(record: &V) -> Option<Value> {
    let raw = raw_auto_selection(record)?;
    if multicc_core::run_config_presets::is_official_global_smart_selection(&raw) {
        return Some(raw);
    }
    let routing = raw.get("routing")?;
    (routing["provider"].as_str() == Some("smart")
        || routing["tiering"].as_str() == Some("intelligence"))
    .then_some(raw)
}

pub(super) fn effective_provider_selection(root: &Path, home: &Path, record: &V) -> Option<Value> {
    let raw = record
        .get("providerSelection")
        .filter(|raw| js::truthy(raw))?;
    let raw = js::to_serde(raw);
    Some(crate::app::run_config_presets::enrich_official_global_smart_selection(root, home, &raw))
}

pub(super) fn effective_smart_selection(root: &Path, home: &Path, record: &V) -> Option<Value> {
    let raw = effective_provider_selection(root, home, record)?;
    if raw.get("mode").and_then(Value::as_str) != Some("auto")
        || raw.get("candidates").and_then(Value::as_array).is_none()
    {
        return None;
    }
    let routing = raw.get("routing")?;
    (routing["provider"].as_str() == Some("smart")
        || routing["tiering"].as_str() == Some("intelligence"))
    .then_some(raw)
}

pub(in crate::ws_chat_native) fn remembered_route(
    root: &Path,
    home: &Path,
    record: &V,
    route: &super::super::route::Route,
) -> Option<V> {
    let effective = effective_provider_selection(root, home, record)?;
    if effective.get("mode").and_then(Value::as_str) != Some("auto")
        || effective
            .get("candidates")
            .and_then(Value::as_array)
            .is_none()
    {
        return None;
    }
    let selection_key = multicc_core::auto_provider_selection_key::key_of(&effective);
    let now = auth_runtime::now_ms() as f64;
    let prev = record.get("autoProviderLastRoute");
    let same_provider = prev
        .and_then(|p| p.get("providerId"))
        .is_some_and(|p| p == &super::super::property(&route.scope, "providerId"));
    // 手动升/降档是一次显式重判：即便落回同一条线路、只换了模型，也从此刻
    // 重新起算缓存保护窗口，而不是继承上一次的 decidedAt。
    let nudged = record
        .get("smartTierNudge")
        .map(js::to_serde)
        .is_some_and(|value| matches!(value.as_str(), Some("up" | "down")));
    let decided_at = if same_provider && !nudged {
        prev.and_then(|p| p.get("decidedAt"))
            .and_then(|v| match v {
                V::Number(n) if n.is_finite() && *n > 0.0 => Some(*n),
                _ => None,
            })
            .unwrap_or(now)
    } else {
        now
    };
    // 缓存复用轮不带新档位（它根本没重判）：此时沿用上次的锚点，否则一次
    // 缓存命中就会把档位抹成空，下一条「继续」又退回按字面判。
    let tier = match route.smart_tier.as_deref() {
        Some(tier) => V::from(tier),
        None => prev
            .and_then(|p| p.get("tier"))
            .filter(|t| matches!(t, V::String(_)))
            .cloned()
            .unwrap_or(V::Null),
    };
    Some(V::object(vec![
        ("cli", super::super::property(&route.scope, "cli")),
        (
            "providerId",
            super::super::property(&route.scope, "providerId"),
        ),
        ("providerName", route.provider_name.clone()),
        ("model", route.model.clone()),
        ("tier", tier),
        ("lastTurn", last_turn(route, None)),
        ("selectionKey", V::from(selection_key)),
        ("decidedAt", V::Number(decided_at)),
        ("lastActiveAt", V::Number(now)),
    ]))
}

/// 失败轮次不锁定故障线路（清空 `providerId` / 缓存锁时间戳），但保留本轮智能判定出的
/// `tier` 锚点（若本轮未重判则保留既有锚点），避免用户紧接着发「继续」时错误退回到更早
/// 轮次的简单档位。
///
/// The failed line itself is kept under `lastTurn`, with the error, so the next
/// turn's judgement knows what ran and why it failed.
pub(in crate::ws_chat_native) fn remembered_route_on_failure(
    root: &Path,
    home: &Path,
    record: &V,
    route: &super::super::route::Route,
    api_error: &V,
) -> Option<V> {
    let effective = effective_smart_selection(root, home, record)?;
    let prev = record.get("autoProviderLastRoute");
    let tier = match route.smart_tier.as_deref() {
        Some(tier) if !tier.trim().is_empty() => Some(tier.trim().to_owned()),
        _ => prev.and_then(|p| p.get("tier")).and_then(|t| match t {
            V::String(s) => {
                let text = s.to_string_lossy();
                let trimmed = text.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_owned())
            }
            _ => None,
        }),
    };
    let selection_key = multicc_core::auto_provider_selection_key::key_of(&effective);
    Some(V::object(vec![
        ("cli", V::Null),
        ("providerId", V::Null),
        ("providerName", V::Null),
        ("model", V::Null),
        ("tier", tier.map_or(V::Null, V::from)),
        ("lastTurn", last_turn(route, Some(api_error))),
        ("selectionKey", V::from(selection_key)),
        ("decidedAt", V::Null),
        ("lastActiveAt", V::Null),
    ]))
}

pub(in crate::ws_chat_native) fn last_route(record: &V) -> Option<Value> {
    let last = record.get("autoProviderLastRoute")?;
    if !matches!(last, V::Object(_)) {
        return None;
    }
    Some(json!({
        "cli":super::super::optional_text(last, "cli"),
        "providerId":super::super::optional_text(last, "providerId"),
        "providerName":super::super::optional_text(last, "providerName"),
        "model":super::super::optional_text(last, "model")
    }))
}

pub(super) fn load_limit_entries(root: &Path) -> Value {
    let limits_file = root.join("provider-limit-cache.db");
    if limits_file.try_exists().unwrap_or(false) {
        provider_limit_store::Store::open_existing(&limits_file)
            .ok()
            .and_then(|store| store.snapshot().ok())
            .map(|snap| js::to_serde(&snap))
            .unwrap_or(Value::Null)
    } else {
        Value::Null
    }
}

pub(in crate::ws_chat_native) fn effective_agy_account_id(
    home: &Path,
    record_json: &Value,
) -> Option<String> {
    record_json["cliAccounts"]["agy"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| multicc_core::agy_accounts::active_id(home))
}

fn is_active_availability_block(entry: &Value, now: f64) -> bool {
    let Some(summary) = entry.get("summary").and_then(Value::as_object) else {
        return false;
    };
    if summary.get("kind").and_then(Value::as_str) != Some("availability") {
        return false;
    }
    if summary.get("revoked") == Some(&Value::Bool(true)) {
        return true;
    }
    let status = summary
        .get("status")
        .and_then(Value::as_str)
        .map(str::to_ascii_lowercase);
    let blocked_until = summary
        .get("blockedUntilMs")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite());
    status.as_deref() == Some("rejected") && blocked_until.is_some_and(|until| until > now)
}

/// Only known direct balance sources are polled. A model name or an
/// inferred pay-as-you-go label on another lane is not a balance endpoint.
pub(super) fn needs_balance_refresh(
    candidate: &multicc_core::smart_routing::SmartCandidateInput,
    now: f64,
) -> bool {
    if candidate.billing_hint != Some(multicc_core::smart_routing::Billing::PayAsYouGo) {
        return false;
    }
    let Some(entry) = &candidate.limit_entry else {
        return true;
    };
    !is_active_availability_block(entry, now)
        && entry["fetchedAt"]
            .as_f64()
            .is_none_or(|at| now - at >= 5.0 * 60_000.0)
}

pub(super) fn limit_entry_for_candidate(
    entries: &Value,
    home: &Path,
    record_json: &Value,
    lane: &str,
    provider_id: &str,
    now: f64,
) -> Option<Value> {
    let key = format!("{lane}:{provider_id}");
    let db_entry = entries
        .get("entries")
        .and_then(|map| {
            // Go used both spellings. Keep an exact failure/limit entry if
            // present, and never share the plan reading with prepaid Zen.
            map.get(&key).or_else(|| match (lane, provider_id) {
                ("opencode", "opencode-native:opencodego") => {
                    map.get("opencode:opencode-native:opencode-go")
                }
                _ => None,
            })
        })
        .cloned();
    if lane != "agy" {
        return db_entry;
    }
    if let Some(existing) = db_entry.as_ref() {
        if is_active_availability_block(existing, now) {
            return Some(existing.clone());
        }
    }
    // A line that names an account reads that account; the bare line reads the
    // one the session is on.
    let acct_id = multicc_core::agy_accounts::line_account(provider_id)
        .map(|account| account.to_owned())
        .or_else(|| effective_agy_account_id(home, record_json));
    multicc_cli_relay::agy_quota::cached_limit_entry(home, acct_id.as_deref()).or(db_entry)
}

pub(super) fn is_candidate_exhausted(
    entries: &Value,
    home: &Path,
    record_json: &Value,
    lane: &str,
    provider_id: &str,
    model: Option<&str>,
    now: f64,
) -> bool {
    let Some(entry) = limit_entry_for_candidate(entries, home, record_json, lane, provider_id, now)
    else {
        return false;
    };
    let facts = json!({"entry": entry, "model": model, "now": now});
    if auto_provider_policy::limit_state(&facts.to_string())
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .is_some_and(|state| state["state"] == "exhausted")
    {
        return true;
    }
    if lane == "agy" && entry.pointer("/summary/groups").is_some() {
        return match model.map(str::trim).filter(|m| !m.is_empty()) {
            Some(m) => {
                !multicc_core::smart_routing::evaluate_quota_health(
                    Some(&entry),
                    now,
                    5.0 * 60_000.0,
                    Some(m),
                    "agy",
                    true,
                    0,
                    None,
                )
                .usable
            }
            None => {
                multicc_core::smart_routing::agy_all_buckets_exhausted(&entry, now, 5.0 * 60_000.0)
            }
        };
    }
    false
}

/// Whether a cache-locked line should be given up instead of reused: the same
/// gate `choose` applies before reusing its sticky line (exhausted, or at/above
/// [`auto_provider_policy::NEAR_LIMIT_PERCENT`] of its window).
pub(super) fn is_candidate_unfit_for_reuse(
    entries: &Value,
    home: &Path,
    record_json: &Value,
    lane: &str,
    provider_id: &str,
    model: Option<&str>,
    now: f64,
) -> bool {
    let Some(entry) = limit_entry_for_candidate(entries, home, record_json, lane, provider_id, now)
    else {
        return false;
    };
    let facts = json!({"entry": entry, "model": model, "now": now});
    if auto_provider_policy::limit_state(&facts.to_string())
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .is_some_and(|state| {
            state["state"] == "exhausted"
                || state["usedPercent"]
                    .as_f64()
                    .is_some_and(|used| used >= auto_provider_policy::NEAR_LIMIT_PERCENT)
        })
    {
        return true;
    }
    if lane == "agy" && entry.pointer("/summary/groups").is_some() {
        return match model.map(str::trim).filter(|m| !m.is_empty()) {
            Some(m) => {
                let health = multicc_core::smart_routing::evaluate_quota_health(
                    Some(&entry),
                    now,
                    5.0 * 60_000.0,
                    Some(m),
                    "agy",
                    true,
                    0,
                    None,
                );
                !health.usable
                    || health
                        .used_percent
                        .is_some_and(|used| used >= auto_provider_policy::NEAR_LIMIT_PERCENT)
            }
            None => {
                multicc_core::smart_routing::agy_all_buckets_exhausted(&entry, now, 5.0 * 60_000.0)
            }
        };
    }
    false
}

pub(super) fn cli_switch_enabled(selection: &Value) -> bool {
    selection
        .get("cliSwitch")
        .is_some_and(multicc_core::js::serde::truthy)
}

#[derive(Clone, Debug)]
pub(super) struct PoolCandidate {
    pub(super) priority: f64,
    pub(super) index: usize,
    pub(super) lane: String,
    pub(super) provider_id: String,
    pub(super) model: Option<String>,
}

pub(super) async fn local_logins(root: &Path) -> Result<LocalLogins, String> {
    let root = root.to_owned();
    super::super::shell::blocking(move || LocalLogins::read(&root).map_err(str::to_owned)).await
}

pub(super) fn filter_terminal_candidates(
    selection: &mut Value,
    logins: &LocalLogins,
) -> Result<(), String> {
    let rows = selection["candidates"]
        .as_array_mut()
        .ok_or("INVALID_AUTO_PROVIDER_CONFIG")?;
    for row in rows.iter_mut() {
        if logins.terminal_disabled(row["providerId"].as_str().unwrap_or_default()) {
            row["enabled"] = json!(false);
        }
    }
    if !rows.iter().any(|row| row["enabled"] != false) {
        return Err("AUTO_PROVIDER_POOL_EXHAUSTED".into());
    }
    Ok(())
}

pub(super) fn agy_unavailable(logins: &LocalLogins, home: &Path, record: &V) -> bool {
    let account = record
        .get("cliAccounts")
        .and_then(|accounts| super::super::optional_text(accounts, "agy"));
    logins.agy_unavailable(home, account.as_deref())
}

pub(super) fn enabled_auto_candidates(
    root: &Path,
    home: &Path,
    record: &V,
    default_lane: &str,
) -> Option<(Value, Vec<PoolCandidate>)> {
    let raw = effective_provider_selection(root, home, record)?;
    if raw.get("mode").and_then(Value::as_str) != Some("auto") {
        return None;
    }
    let rows = raw.get("candidates")?.as_array()?;
    let logins = LocalLogins::read(root).ok()?;
    let mut out: Vec<PoolCandidate> = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| row.get("enabled") != Some(&Value::Bool(false)))
        .filter_map(|(index, row)| {
            let id = row.get("providerId").and_then(Value::as_str)?.trim();
            if id.is_empty() {
                return None;
            }
            let lane_raw = row
                .get("cli")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(default_lane);
            let lane = multicc_core::cli_capability::name_of(lane_raw);
            if logins.terminal_disabled(id)
                || (lane == "agy" && agy_unavailable(&logins, home, record))
            {
                return None;
            }
            let priority = row
                .get("priority")
                .and_then(Value::as_f64)
                .filter(|p| p.is_finite())
                .unwrap_or(index as f64);
            let model = row
                .get("model")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|m| !m.is_empty())
                .map(ToOwned::to_owned);
            Some(PoolCandidate {
                priority,
                index,
                lane,
                provider_id: id.to_owned(),
                model,
            })
        })
        .collect();
    out.sort_by(|a, b| {
        a.priority
            .partial_cmp(&b.priority)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.index.cmp(&b.index))
    });
    Some((raw, out))
}

/// Pick the next cross-CLI candidate when the active CLI's candidates are
/// exhausted and `providerSelection.cliSwitch` is enabled.
pub(in crate::ws_chat_native) fn next_cross_cli_candidate(
    root: &Path,
    home: &Path,
    record: &V,
    attempted_providers: &[String],
    attempted_clis: &[String],
) -> Option<(String, String, Option<String>)> {
    let current_lane = multicc_core::cli_capability::name_of(&super::super::store::cli(record));
    let (selection, candidates) = enabled_auto_candidates(root, home, record, &current_lane)?;
    if !cli_switch_enabled(&selection) {
        return None;
    }
    let now = auth_runtime::now_ms();
    let entries = load_limit_entries(root);
    let record_json = js::to_serde(record);
    let mut healthy = Vec::new();
    let mut cooling = Vec::new();
    for cand in candidates {
        if cand.lane == current_lane
            || attempted_clis.iter().any(|c| c == &cand.lane)
            || attempted_providers.iter().any(|p| p == &cand.provider_id)
            || !multicc_core::cli_switch::SUPPORTED_CHAT_CLIS.contains(&cand.lane.as_str())
        {
            continue;
        }
        if is_candidate_exhausted(
            &entries,
            home,
            &record_json,
            &cand.lane,
            &cand.provider_id,
            cand.model.as_deref(),
            now,
        ) {
            continue;
        }
        let health = multicc_core::route_health::evaluate_route(
            Some(root),
            &cand.lane,
            &cand.provider_id,
            cand.model.as_deref(),
            now,
        );
        if health.state == "cooling_down" {
            // Same rule as the same-lane fallback: a hard-blocked cross-CLI
            // target is never the last resort.
            if health.hard_blocked {
                continue;
            }
            cooling.push(cand);
        } else {
            healthy.push(cand);
        }
    }
    healthy
        .into_iter()
        .chain(cooling)
        .next()
        .map(|cand| (cand.lane, cand.provider_id, cand.model))
}

/// At turn start, if every enabled candidate on the session's current CLI is
/// exhausted or cooling down while `cliSwitch` is enabled and another CLI has
/// a healthy candidate, return that target CLI so `prepare_turn` can hand off
/// cleanly before launching a doomed attempt.
pub(in crate::ws_chat_native) fn should_preempt_cross_cli(
    root: &Path,
    home: &Path,
    record: &V,
) -> Option<String> {
    let current_lane = multicc_core::cli_capability::name_of(&super::super::store::cli(record));
    let (selection, candidates) = enabled_auto_candidates(root, home, record, &current_lane)?;
    if !cli_switch_enabled(&selection) {
        return None;
    }
    let now = auth_runtime::now_ms();
    let entries = load_limit_entries(root);
    let record_json = js::to_serde(record);
    let has_healthy_current = candidates
        .iter()
        .filter(|cand| cand.lane == current_lane)
        .any(|cand| {
            !is_candidate_exhausted(
                &entries,
                home,
                &record_json,
                &cand.lane,
                &cand.provider_id,
                cand.model.as_deref(),
                now,
            ) && multicc_core::route_health::evaluate_route(
                Some(root),
                &cand.lane,
                &cand.provider_id,
                cand.model.as_deref(),
                now,
            )
            .state
                != "cooling_down"
        });
    if has_healthy_current {
        return None;
    }
    candidates
        .into_iter()
        .filter(|cand| {
            cand.lane != current_lane
                && multicc_core::cli_switch::SUPPORTED_CHAT_CLIS.contains(&cand.lane.as_str())
        })
        .find(|cand| {
            !is_candidate_exhausted(
                &entries,
                home,
                &record_json,
                &cand.lane,
                &cand.provider_id,
                cand.model.as_deref(),
                now,
            ) && multicc_core::route_health::evaluate_route(
                Some(root),
                &cand.lane,
                &cand.provider_id,
                cand.model.as_deref(),
                now,
            )
            .state
                != "cooling_down"
        })
        .map(|cand| cand.lane)
}

pub(super) fn stored_catalog(root: &Path) -> Result<Option<Vec<Value>>, String> {
    provider_store::read(&root.join("providers.json"))?
        .map(|value| {
            value
                .as_array()
                .or_else(|| value["providers"].as_array())
                .cloned()
                .ok_or_else(|| "PROVIDER_STORE_INVALID_SCHEMA".into())
        })
        .transpose()
}

pub(super) fn catalog(root: &Path) -> Result<Vec<Value>, String> {
    stored_catalog(root)?.ok_or_else(|| "provider_not_found".into())
}

pub(super) fn is_official_claude_record(provider: &Value) -> bool {
    provider["builtinOfficial"] == true || provider_catalog::is_official(provider).unwrap_or(false)
}

pub(in crate::ws_chat_native) const DEFAULT_STREAM_IDLE_TIMEOUT_MS: u64 = 90_000;
const MIN_STREAM_IDLE_TIMEOUT_MS: u64 = 10_000;
const MAX_STREAM_IDLE_TIMEOUT_MS: u64 = 600_000;

/// 线路记录里的 `settingsConfig.streamIdleTimeoutMs`（对象或 JSON 字符串两种形态都认）。
/// 缺失或非法值回默认 90 秒；给值则钳制到 10 秒–600 秒（外层还有 cli-runner 的帧死线兜底）。
pub(in crate::ws_chat_native) fn stream_idle_timeout_ms_of(record: &Value) -> u64 {
    let config = match record.get("settingsConfig") {
        Some(Value::String(raw)) => serde_json::from_str::<Value>(raw).unwrap_or(Value::Null),
        Some(v) => v.clone(),
        None => return DEFAULT_STREAM_IDLE_TIMEOUT_MS,
    };
    let raw = config.get("streamIdleTimeoutMs");
    let ms = raw
        .and_then(Value::as_u64)
        .or_else(|| raw.and_then(Value::as_f64).map(|f| f as u64));
    match ms {
        Some(v) if v > 0 => v.clamp(MIN_STREAM_IDLE_TIMEOUT_MS, MAX_STREAM_IDLE_TIMEOUT_MS),
        _ => DEFAULT_STREAM_IDLE_TIMEOUT_MS,
    }
}

pub(super) fn official_account_id_from_record(
    kind: &str,
    provider: &Value,
    id: &str,
) -> Option<String> {
    let cfg = match provider.get("settingsConfig") {
        Some(Value::String(raw)) => serde_json::from_str::<Value>(raw).unwrap_or(Value::Null),
        Some(v) => v.clone(),
        None => Value::Null,
    };
    if let Some(acct) = cfg["officialAccount"]["id"]
        .as_str()
        .filter(|acct| multicc_core::official_accounts::valid_id(acct))
    {
        return Some(acct.to_owned());
    }
    let prefix = format!("{kind}-official-");
    id.strip_prefix(&prefix)
        .filter(|acct| multicc_core::official_accounts::valid_id(acct))
        .map(str::to_owned)
}

pub(super) fn claude_official_account_id(provider: &Value, id: &str) -> Option<String> {
    official_account_id_from_record("claude", provider, id)
}

pub(super) fn codex_official_account_id(provider: &Value, id: &str) -> Option<String> {
    official_account_id_from_record("codex", provider, id)
}

pub(super) fn read_claude_official_token_sync(
    home: &Path,
    account_id: &str,
) -> Result<String, String> {
    let file = multicc_core::account_subscription::claude_account_file(home, account_id);
    let data = multicc_core::official_accounts::credential(&file, "readJson", None, false, None)
        .unwrap_or(Value::Null);
    let stored = multicc_core::provider_credentials::stored(&data);
    let usable = multicc_core::provider_credentials::run(&json!({
        "operation": "usable",
        "stored": stored,
        "now": auth_runtime::now_ms(),
        "margin": 0,
    }))
    .map_err(|_| "provider_credential_unavailable".to_owned())?;
    usable["token"]
        .as_str()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            usable["reason"]
                .as_str()
                .unwrap_or("provider_credential_unavailable")
                .to_owned()
        })
}

pub(super) fn claude_official_base_url() -> Option<String> {
    std::env::var("CLAUDE_OFFICIAL_BASE_URL")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

pub(in crate::ws_chat_native) fn is_legacy_claude_official(root: &Path, id: &str) -> bool {
    if id == "claude-official" {
        return true;
    }
    stored_catalog(root).ok().flatten().is_some_and(|rows| {
        rows.iter()
            .find(|row| row["id"] == id && row["appType"] == "claude")
            .is_some_and(|row| provider_catalog::is_official(row).unwrap_or(false))
    })
}

pub(super) fn lookup_claude_provider(
    root: &Path,
    home: &Path,
    stored: &[Value],
    id: &str,
) -> Result<Option<Value>, String> {
    if id == "claude-official"
        || provider_catalog::is_official_provider_id("claude", Some(&json!(id)))
    {
        return provider_catalog::lookup(root, home, "claude", id)
            .map_err(|()| "provider_lookup_failed".into());
    }
    let Some(row) = stored
        .iter()
        .find(|provider| provider["id"] == id && provider["appType"] == "claude")
    else {
        return Ok(None);
    };
    if provider_catalog::is_official(row).unwrap_or(false) {
        return provider_catalog::lookup(root, home, "claude", id)
            .map_err(|()| "provider_lookup_failed".into());
    }
    Ok(Some(row.clone()))
}

pub(super) async fn refresh_expired_claude_candidates(
    app: &Arc<crate::app::App>,
    selection: &Value,
    attempted: &[String],
) {
    let Some(rows) = selection["candidates"].as_array() else {
        return;
    };
    let mut to_refresh = Vec::new();
    for row in rows {
        if row["enabled"] == false {
            continue;
        }
        let Some(id) = row["providerId"].as_str() else {
            continue;
        };
        if attempted.iter().any(|seen| seen == id) {
            continue;
        }
        if let Some(acct_id) = id
            .strip_prefix("claude-official-")
            .filter(|acct| multicc_core::official_accounts::valid_id(acct))
        {
            let home = app.home_dir.clone();
            let acct = acct_id.to_owned();
            let needs_refresh = tokio::task::spawn_blocking(move || {
                matches!(
                    read_claude_official_token_sync(&home, &acct)
                        .err()
                        .as_deref(),
                    Some("access_token_expired")
                )
            })
            .await
            .unwrap_or(false);
            if needs_refresh && !to_refresh.iter().any(|existing| existing == acct_id) {
                to_refresh.push(acct_id.to_owned());
            }
        }
    }
    for acct_id in to_refresh {
        let _ = crate::app::account_routes::refresh_account(
            app,
            multicc_core::official_accounts::Vendor::Claude,
            &acct_id,
            true,
        )
        .await;
    }
}

pub(super) fn lookup_codex_provider(
    root: &Path,
    home: &Path,
    stored: &[Value],
    id: &str,
) -> Result<Option<Value>, String> {
    if id != "codex-official"
        && provider_catalog::is_official_provider_id("codex", Some(&json!(id)))
    {
        return provider_catalog::lookup(root, home, "codex", id)
            .map_err(|()| "provider_lookup_failed".into());
    }
    Ok(stored
        .iter()
        .find(|provider| provider["id"] == id && provider["appType"] == "codex")
        .cloned())
}

pub(super) struct ProviderNameCache {
    pub(super) path: std::path::PathBuf,
    pub(super) stamp: Option<(std::time::SystemTime, u64)>,
    pub(super) names: std::sync::Arc<std::collections::HashMap<String, String>>,
}

pub(crate) fn provider_names(
    root: &Path,
) -> std::sync::Arc<std::collections::HashMap<String, String>> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<Option<ProviderNameCache>>> =
        std::sync::OnceLock::new();
    let file = root.join("providers.json");
    let stamp = std::fs::metadata(&file)
        .ok()
        .and_then(|meta| Some((meta.modified().ok()?, meta.len())));
    let lock = CACHE.get_or_init(|| std::sync::Mutex::new(None));
    if let Ok(guard) = lock.lock() {
        if let Some(cached) = guard.as_ref() {
            if cached.path == file && cached.stamp == stamp {
                return cached.names.clone();
            }
        }
    }
    let mut names = std::collections::HashMap::new();
    names.insert("claude-official".into(), "同 Claude 终端".into());
    names.insert("codex-official".into(), "同 Codex 终端".into());
    if let Ok(list) = catalog(root) {
        for item in list {
            if let (Some(id), Some(name)) = (
                item["id"].as_str().filter(|s| !s.is_empty()),
                item["name"].as_str().filter(|s| !s.is_empty()),
            ) {
                names.insert(id.to_owned(), name.to_owned());
            }
        }
    }
    let arc = std::sync::Arc::new(names);
    if let Ok(mut guard) = lock.lock() {
        *guard = Some(ProviderNameCache {
            path: file,
            stamp,
            names: arc.clone(),
        });
    }
    arc
}

pub(crate) fn provider_names_with_home(
    root: &Path,
    home: &Path,
) -> std::sync::Arc<std::collections::HashMap<String, String>> {
    struct HomeProviderNameCache {
        root: std::path::PathBuf,
        home: std::path::PathBuf,
        stamp: Option<(std::time::SystemTime, u64)>,
        cached_at: std::time::Instant,
        names: std::sync::Arc<std::collections::HashMap<String, String>>,
    }
    static CACHE: std::sync::OnceLock<std::sync::Mutex<Option<HomeProviderNameCache>>> =
        std::sync::OnceLock::new();
    let file = root.join("providers.json");
    let stamp = std::fs::metadata(&file)
        .ok()
        .and_then(|meta| Some((meta.modified().ok()?, meta.len())));
    let lock = CACHE.get_or_init(|| std::sync::Mutex::new(None));
    if let Ok(guard) = lock.lock() {
        if let Some(cached) = guard.as_ref() {
            if cached.root == root
                && cached.home == home
                && cached.stamp == stamp
                && cached.cached_at.elapsed() < std::time::Duration::from_secs(10)
            {
                return cached.names.clone();
            }
        }
    }
    let mut names = (*provider_names(root)).clone();
    if let Ok(rows) = provider_catalog::list(root, home, "") {
        for item in rows {
            if let (Some(id), Some(name)) = (
                item["id"].as_str().filter(|s| !s.is_empty()),
                item["name"].as_str().filter(|s| !s.is_empty()),
            ) {
                names.insert(id.to_owned(), name.to_owned());
            }
        }
    }
    let arc = std::sync::Arc::new(names);
    if let Ok(mut guard) = lock.lock() {
        *guard = Some(HomeProviderNameCache {
            root: root.to_path_buf(),
            home: home.to_path_buf(),
            stamp,
            cached_at: std::time::Instant::now(),
            names: arc.clone(),
        });
    }
    arc
}

#[cfg(test)]
pub(crate) fn resolve_provider_name(root: &Path, id: &str) -> Option<String> {
    if id.is_empty() || id == "_default_" {
        return None;
    }
    provider_names(root).get(id).cloned()
}

pub(crate) fn resolve_provider_name_in(root: &Path, home: &Path, id: &str) -> Option<String> {
    if id.is_empty() || id == "_default_" {
        return None;
    }
    if let Some(line) = multicc_core::provider_registry::NativeProviderLine::parse(id) {
        return Some(line.name().to_owned());
    }
    if provider_catalog::is_official_provider_id("claude", Some(&json!(id)))
        || provider_catalog::is_official_provider_id("codex", Some(&json!(id)))
    {
        if let Ok(Some(row)) = provider_catalog::lookup(root, home, "", id) {
            if let Some(name) = row["name"].as_str().filter(|s| !s.is_empty()) {
                return Some(name.to_owned());
            }
        }
    }
    provider_names(root).get(id).cloned()
}

pub(in crate::ws_chat_native) fn selection(record: &V) -> Result<Option<Value>, String> {
    let Some(raw) = record
        .get("providerSelection")
        .filter(|raw| js::truthy(raw))
    else {
        return Ok(None);
    };
    let raw = js::to_serde(raw);
    selection_from_value(&raw)
}

pub(super) fn selection_from_value(raw: &Value) -> Result<Option<Value>, String> {
    if !js::serde::truthy(raw) {
        return Ok(None);
    }
    let list = raw["candidates"]
        .as_array()
        .filter(|rows| (1..=64).contains(&rows.len()))
        .ok_or("INVALID_AUTO_PROVIDER_CONFIG")?;
    if raw["mode"] != "auto" {
        return Err("unsupported_auto_provider_selection".into());
    }
    let routing = &raw["routing"];
    let smart = (js::serde::truthy(routing)
        && (routing["provider"] == "smart" || routing["tiering"] == "intelligence"))
        || raw["pick"] == "smart"
        || raw["tiering"] == "intelligence";
    let candidates: Vec<_> = list
        .iter()
        .enumerate()
        .filter(|(_, row)| {
            row["providerId"].as_str().is_some_and(|id| !id.is_empty())
                && row["cli"]
                    .as_str()
                    .is_none_or(|cli| matches!(cli, "" | "claude" | "claude-exp"))
        })
        .map(|(index, row)| {
            let mut candidate = json!({
                "providerId": row["providerId"], "cli": "claude",
                "model": row["model"].as_str(), "effort": row["effort"].as_str(),
                "autoModel": row["autoModel"] == true,
                "priority": row["priority"].as_f64().unwrap_or(index as f64),
                "enabled": row["enabled"] != false,
            });
            if let Some(flag) = row["claudeWorkflow"].as_bool() {
                candidate["claudeWorkflow"] = json!(flag);
            }
            candidate
        })
        .collect();
    if candidates.is_empty() {
        return Err("unsupported_auto_provider_selection".into());
    }
    let mut normalized = json!({
        "version":1,"mode":"auto","protocol":"anthropic",
        "maxAttempts":raw["maxAttempts"],"sticky":raw["sticky"] != false,
        "preferMaxQuota":raw["preferMaxQuota"] != false,
        "allowCrossTrust":raw["allowCrossTrust"] == true,
        "candidates":candidates
    });
    if smart {
        normalized["routing"] = if routing.is_object() {
            routing.clone()
        } else {
            json!({"provider":"smart","tiering":"intelligence"})
        };
    }
    Ok(Some(normalized))
}

pub(super) fn push_unique_model(models: &mut Vec<String>, raw: &str) {
    let trimmed = raw.trim();
    if !trimmed.is_empty() && !models.iter().any(|existing| existing == trimmed) {
        models.push(trimmed.to_string());
    }
}

pub(super) fn push_catalog_models(models: &mut Vec<String>, items: Option<&Vec<Value>>) {
    let Some(items) = items else {
        return;
    };
    for item in items {
        if let Some(v) = item
            .as_str()
            .or_else(|| item["model"].as_str())
            .or_else(|| item["id"].as_str())
        {
            push_unique_model(models, v);
        }
    }
}

pub(super) fn read_official_claude_models(data_root: &Path) -> Vec<String> {
    let cache_path = data_root.join(multicc_core::claude_models::CACHE_FILE_NAME);
    if let Ok(raw) = std::fs::read_to_string(&cache_path) {
        if let Ok(parsed) = serde_json::from_str::<Value>(&raw) {
            let mut from_cache = Vec::new();
            push_catalog_models(&mut from_cache, parsed["models"].as_array());
            if !from_cache.is_empty() {
                return from_cache;
            }
        }
    }
    multicc_core::claude_models::fallback_models()
        .into_iter()
        .map(|m| m.model)
        .collect()
}

pub(super) fn collect_provider_models(provider: &Provider) -> Vec<String> {
    let mut models = Vec::new();
    for key in MODEL_KEYS {
        if let Some(v) = provider.env[key].as_str() {
            push_unique_model(&mut models, v);
        }
    }
    push_catalog_models(&mut models, provider.provider["modelOptions"].as_array());
    // 原始 providers.json 记录不含 API 层的 modelOptions，完整模型表在
    // settingsConfig.modelCatalog.models 与 relayModelCatalog.models 中。
    push_catalog_models(
        &mut models,
        provider.provider["settingsConfig"]["modelCatalog"]["models"].as_array(),
    );
    push_catalog_models(
        &mut models,
        provider.provider["relayModelCatalog"]["models"].as_array(),
    );
    // 官方 Claude 账号 env 为空，从本机 claude-models 缓存 / 内置表补齐前沿可选模型。
    let is_official_claude = provider.protocol == "claude"
        && (provider.claude_official_token.is_some()
            || provider.provider["builtinOfficial"] == true
            || provider.provider["isOfficial"] == true);
    if models.is_empty() && is_official_claude {
        for m in read_official_claude_models(&provider.data_root) {
            push_unique_model(&mut models, &m);
        }
    }
    models
}

/// 本轮判定可用的会话元信息：上一轮真实的单请求上下文水位与已发生的轮次数。
///
/// 这是新设计的判定单元「会话状态 × 当前消息」里的会话那一半：没有它，一条
/// 「继续」在判定器眼里和首轮的「你好」完全同形。
pub(super) fn session_eval_meta(record: &Value) -> (u64, usize) {
    let usage = &record["lastContextUsage"];
    let context_tokens = usage["lastRequest"]["contextTokens"]
        .as_u64()
        .filter(|n| *n > 0)
        .unwrap_or(0);
    let turn_count = usage["requestCount"].as_u64().unwrap_or(0) as usize;
    (context_tokens, turn_count)
}

/// 上次智能判定留下的档位锚点。
pub(super) fn parse_task_tier(raw: &str) -> Option<multicc_core::smart_routing::TaskTier> {
    match raw.trim() {
        "simple" => Some(multicc_core::smart_routing::TaskTier::Simple),
        "standard" => Some(multicc_core::smart_routing::TaskTier::Standard),
        "complex" => Some(multicc_core::smart_routing::TaskTier::Complex),
        "frontier" => Some(multicc_core::smart_routing::TaskTier::Frontier),
        _ => None,
    }
}

pub(super) fn last_route_tier(record: &Value) -> Option<multicc_core::smart_routing::TaskTier> {
    parse_task_tier(record["autoProviderLastRoute"]["tier"].as_str()?)
}

/// What a finished turn ran and how it ended, stored as
/// `autoProviderLastRoute.lastTurn` and read back by [`last_route_turn`].
pub(super) fn last_turn(route: &super::super::route::Route, failure: Option<&V>) -> V {
    let scope = js::to_serde(&route.scope);
    let text = |value: &Value| value.as_str().map_or(V::Null, V::from);
    let mut fields = vec![
        ("cli", text(&scope["cli"])),
        ("providerId", text(&scope["providerId"])),
        ("providerName", route.provider_name.clone()),
        ("model", route.model.clone()),
        ("effort", route.effort.as_deref().map_or(V::Null, V::from)),
        (
            "outcome",
            V::from(if failure.is_some() {
                "failed"
            } else {
                "succeeded"
            }),
        ),
    ];
    if let Some(error) = failure.map(js::to_serde) {
        let summary = ["rootCause", "reason"]
            .iter()
            .find_map(|key| {
                error[*key]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .map(|s| s.chars().take(160).collect::<String>());
        fields.push((
            "error",
            V::object(vec![
                ("category", text(&error["category"])),
                (
                    "httpStatus",
                    error["httpStatus"].as_f64().map_or(V::Null, V::Number),
                ),
                ("summary", summary.map_or(V::Null, V::from)),
            ]),
        ));
    }
    V::object(fields)
}

/// The session's previous turn, read back from `autoProviderLastRoute`. A record
/// written before `lastTurn` existed yields what its top-level fields carry.
pub(super) fn last_route_turn(record: &Value) -> Option<multicc_core::smart_routing::PreviousTurn> {
    let route = &record["autoProviderLastRoute"];
    let turn = if route["lastTurn"].is_object() {
        &route["lastTurn"]
    } else {
        route
    };
    let text = |value: &Value| {
        value
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
    };
    let error = &turn["error"];
    let previous = multicc_core::smart_routing::PreviousTurn {
        cli: text(&turn["cli"]),
        provider_id: text(&turn["providerId"]),
        provider_name: text(&turn["providerName"]),
        model: text(&turn["model"]),
        effort: text(&turn["effort"]),
        tier: last_route_tier(record),
        failed: turn["outcome"] == "failed",
        error: error
            .is_object()
            .then(|| multicc_core::smart_routing::PreviousTurnError {
                category: text(&error["category"]),
                http_status: error["httpStatus"]
                    .as_f64()
                    .filter(|n| (100.0..600.0).contains(n))
                    .map(|n| n as u16),
                summary: text(&error["summary"]),
            }),
    };
    (previous != Default::default()).then_some(previous)
}

pub(super) fn collect_codex_provider_models(
    config: &Value,
    home: &Path,
    is_official: bool,
) -> Vec<String> {
    multicc_core::provider_catalog::codex_model_options(home, config, is_official)
}

pub(super) fn collect_agy_provider_info(
    home: &Path,
    record_json: &Value,
) -> (String, Vec<String>, bool) {
    agy_provider_info(home, effective_agy_account_id(home, record_json).as_deref())
}

/// The agy accounts smart routing may land on: every logged-in account on this
/// machine, the one the session is on first. Empty when none can be listed, and
/// the caller keeps the bare line.
pub(super) fn agy_pool_accounts(home: &Path, record_json: &Value) -> Vec<String> {
    let mut ids: Vec<String> = multicc_core::agy_accounts::list_accounts(home)
        .into_iter()
        .filter(|row| row["loggedIn"] != false)
        .filter_map(|row| row["id"].as_str().map(str::to_owned))
        .filter(|id| multicc_core::agy_accounts::has_account(home, id))
        .collect();
    if let Some(effective) = effective_agy_account_id(home, record_json) {
        if let Some(at) = ids.iter().position(|id| *id == effective) {
            let first = ids.remove(at);
            ids.insert(0, first);
        }
    }
    ids
}

/// Display name, model ids and official flag of one agy account.
pub(super) fn agy_provider_info(home: &Path, account: Option<&str>) -> (String, Vec<String>, bool) {
    let active = account.map(str::trim).filter(|s| !s.is_empty());
    let (provider_name, is_official) = match active {
        Some(acct_id) => {
            if let Some((label, _)) = multicc_core::agy_accounts::get_remote_account(home, acct_id)
            {
                let trimmed = label.trim();
                let decorated = if trimmed.is_empty() {
                    "Antigravity · 远程共享".to_string()
                } else if trimmed.contains("借用")
                    || trimmed.contains("借道")
                    || trimmed.contains("共享")
                {
                    format!("Antigravity · {trimmed}")
                } else {
                    format!("Antigravity · {trimmed} · 远程共享")
                };
                (decorated, false)
            } else if let Some(label) =
                multicc_core::agy_accounts::get_local_account_label(home, acct_id)
            {
                let trimmed = label.trim();
                let name = if trimmed.is_empty() {
                    "Antigravity".to_string()
                } else {
                    format!("Antigravity · {trimmed}")
                };
                (name, true)
            } else {
                ("Antigravity".to_string(), true)
            }
        }
        None => ("Antigravity".to_string(), true),
    };
    let key = active
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| "__default__".to_string());
    let cache_path = multicc_core::agy_accounts::account_root(home)
        .join("model-cache")
        .join(format!("{key}.json"));
    let mut models = Vec::new();
    // A listing the vendor has had a week to change names in is no listing.
    let listed = std::fs::metadata(&cache_path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|stamp| stamp.elapsed().ok())
        .is_some_and(|age| age.as_millis() as f64 <= multicc_core::lane_models::LISTING_MAX_AGE_MS);
    if listed {
        if let Ok(raw) = std::fs::read_to_string(&cache_path) {
            if let Ok(parsed) = serde_json::from_str::<Value>(&raw) {
                if let Some(map) = parsed["models"].as_object() {
                    for model_id in map.keys() {
                        push_unique_model(&mut models, model_id);
                    }
                }
            }
        }
    }
    (provider_name, models, is_official)
}

/// How long an account's model listing counts as current, and how long to wait
/// before re-taking one that is not.
const AGY_MODEL_LIST_FRESH_MS: u64 = 6 * 3_600_000;
const AGY_MODEL_LIST_RETRY_MS: u64 = 10 * 60_000;

/// An account the pool can route to launches with the models its listing names,
/// so a listing older than a few hours is re-taken in the background, at most
/// once per account every ten minutes. Nothing here blocks the routing.
pub(super) async fn ensure_agy_model_cache(home: &Path, account: &str) {
    let path = multicc_core::agy_accounts::account_root(home)
        .join("model-cache")
        .join(format!("{account}.json"));
    let age_ms = |file: &Path| {
        std::fs::metadata(file)
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|stamp| stamp.elapsed().ok())
            .map_or(u64::MAX, |age| age.as_millis() as u64)
    };
    if age_ms(&path) <= AGY_MODEL_LIST_FRESH_MS {
        return;
    }
    static ASKED: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, std::time::Instant>>,
    > = std::sync::OnceLock::new();
    let asked = ASKED.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    let Ok(mut asked) = asked.lock() else {
        return;
    };
    if asked
        .get(account)
        .is_some_and(|at| (at.elapsed().as_millis() as u64) < AGY_MODEL_LIST_RETRY_MS)
    {
        return;
    }
    asked.insert(account.to_owned(), std::time::Instant::now());
    drop(asked);
    let account = account.to_owned();
    tokio::spawn(async move {
        let _ = multicc_cli_relay::agy_catalog::resolve_models(Some(&account), true).await;
    });
}

pub(super) fn load_base_quota_guard_config(root: &Path, now_ms: f64) -> V {
    let env: serde_json::Map<String, Value> = std::env::vars()
        .filter(|(k, _)| k.starts_with("MULTICC_QUOTA_GUARD"))
        .map(|(k, v)| (k, v.into()))
        .collect();
    multicc_core::quota_guard::Guard::new(Some(root.join("quota-guard.json")))
        .config(&js::from_serde(&Value::Object(env)), now_ms)
}

/// One line a selection row stands for: provider id, name, model, models, official.
type PoolLine = (String, String, Option<String>, Vec<String>, bool);

pub(super) fn quota_guard_blocked_reason(
    base_config: &V,
    stored_list: &[Value],
    lane: &str,
    provider_id: &str,
    limit_entry: Option<&Value>,
    now_ms: f64,
) -> Option<String> {
    let entry = limit_entry?;
    let override_val = stored_list
        .iter()
        .find(|p| p["id"].as_str() == Some(provider_id) && p["appType"].as_str() == Some(lane))
        .and_then(|p| p.get("quotaGuard"));
    let (applies, effective) = multicc_core::quota_guard::effective_provider_config(
        &js::from_serde(&json!(provider_id)),
        override_val,
        base_config,
    );
    if !applies {
        return None;
    }
    let verdict = js::to_serde(&multicc_core::quota_guard::guard_verdict(
        &js::from_serde(entry),
        &effective,
        now_ms,
    ));
    (verdict["blocked"] == true).then(|| {
        verdict["reason"]
            .as_str()
            .unwrap_or("quota_guard")
            .to_string()
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_smart_candidates_for_pool(
    root: &Path,
    home: &Path,
    record_json: &Value,
    selection: &Value,
    logins: &LocalLogins,
    home_cli: &str,
    allow_cross_cli: bool,
    attempted_providers: &[String],
    attempted_clis: &[String],
) -> (
    Vec<String>,
    Vec<multicc_core::smart_routing::SmartCandidateInput>,
) {
    let now = auth_runtime::now_ms();
    let base_guard_config = load_base_quota_guard_config(root, now as f64);
    let limits_file = root.join("provider-limit-cache.db");
    let snap_json = provider_limit_store::Store::open_existing(&limits_file)
        .ok()
        .and_then(|store| store.snapshot().ok())
        .map(|snap| js::to_serde(&snap))
        .unwrap_or(Value::Null);
    if let Some(map) = snap_json.get("entries").and_then(Value::as_object) {
        for (k, entry) in map {
            if let Some((cli, pid)) = k.split_once(':') {
                multicc_core::route_health::sync_limit_entry(Some(root), cli, pid, entry, now);
            }
        }
    }
    let notes = multicc_core::route_health::active_context_notes(Some(root), now);
    let mut smart_cands = Vec::new();
    let list = stored_catalog(root).ok().flatten().unwrap_or_default();
    let Some(rows) = selection["candidates"].as_array() else {
        return (notes, smart_cands);
    };
    let mut next_extra_index = rows.len();
    let mut agy_accounts = None;
    for (idx, row) in rows.iter().enumerate() {
        if row["enabled"] == false {
            continue;
        }
        let Some(id) = row["providerId"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if logins.terminal_disabled(id) || attempted_providers.iter().any(|seen| seen == id) {
            continue;
        }
        let lane_raw = row["cli"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(home_cli);
        let lane = multicc_core::cli_capability::name_of(lane_raw);
        if attempted_clis.iter().any(|seen| seen == &lane) {
            continue;
        }
        if !allow_cross_cli && lane != home_cli {
            continue;
        }
        if allow_cross_cli
            && lane != home_cli
            && !multicc_core::cli_switch::SUPPORTED_CHAT_CLIS.contains(&lane.as_str())
        {
            continue;
        }
        let row_model = row["model"]
            .as_str()
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(ToOwned::to_owned);
        // One selection row is one line, except agy: its row is the lane, and every
        // account on this machine is a line of its own, as each Claude and Codex
        // account already is. A session that sees only the account it is on
        // never routes to another one that still has quota.
        let lines: Vec<PoolLine> = match lane.as_str() {
            "claude" => {
                let Ok(Some(config)) = lookup_claude_provider(root, home, &list, id) else {
                    continue;
                };
                let (name, model, models, official) = match Provider::configured_claude(
                    config.clone(),
                    id.to_owned(),
                    row_model.clone(),
                    home,
                    root,
                ) {
                    Ok(Some(provider)) => (
                        provider.name.clone(),
                        provider.model.clone(),
                        collect_provider_models(&provider),
                        provider.provider["isOfficial"] == true
                            || provider.provider["builtinOfficial"] == true,
                    ),
                    Ok(None) => (
                        config["name"].as_str().unwrap_or(id).to_owned(),
                        row_model,
                        read_official_claude_models(root),
                        true,
                    ),
                    Err(_) => continue,
                };
                vec![(id.to_owned(), name, model, models, official)]
            }
            "codex" => {
                let (name, model, models, official) = if id == "codex-official" {
                    let models = collect_codex_provider_models(&Value::Null, home, true);
                    let model = multicc_core::provider_catalog::resolve_codex_model(
                        home,
                        &Value::Null,
                        true,
                        row_model,
                    );
                    ("Codex Official".to_string(), model, models, true)
                } else {
                    let Ok(Some(config)) = lookup_codex_provider(root, home, &list, id) else {
                        continue;
                    };
                    let official = config["isOfficial"] == true
                        || config["builtinOfficial"] == true
                        || provider_catalog::is_official_provider_id("codex", Some(&json!(id)))
                        || provider_catalog::official_codex(&config);
                    let name = config["name"].as_str().unwrap_or(id).to_owned();
                    let models = collect_codex_provider_models(&config, home, official);
                    let model = multicc_core::provider_catalog::resolve_codex_model(
                        home, &config, official, row_model,
                    );
                    (name, model, models, official)
                };
                vec![(id.to_owned(), name, model, models, official)]
            }
            "agy" => {
                let accounts =
                    agy_accounts.get_or_insert_with(|| agy_pool_accounts(home, record_json));
                if accounts.is_empty() {
                    // The local-login toggle applies only to the machine's
                    // default login. Never resurrect a signed-out pin as it.
                    if logins.agy_disabled || effective_agy_account_id(home, record_json).is_some()
                    {
                        continue;
                    }
                    let (name, models, official) = collect_agy_provider_info(home, record_json);
                    vec![(id.to_owned(), name, row_model, models, official)]
                } else {
                    accounts
                        .iter()
                        .map(|account| {
                            let (name, models, official) = agy_provider_info(home, Some(account));
                            (
                                multicc_core::agy_accounts::account_line_id(account),
                                name,
                                row_model.clone(),
                                models,
                                official,
                            )
                        })
                        .collect()
                }
            }
            other_lane => {
                let native_name = multicc_core::provider_registry::NativeProviderLine::parse(id)
                    .filter(|line| line.cli() == other_lane)
                    .map(|line| line.name().to_owned());
                let name = native_name.unwrap_or_else(|| {
                    list.iter()
                        .find(|p| p["id"].as_str() == Some(id))
                        .and_then(|p| p["name"].as_str())
                        .unwrap_or(id)
                        .to_owned()
                });
                let official = multicc_core::provider_registry::NativeProviderLine::parse(id)
                    .is_some()
                    || provider_catalog::is_official_provider_id(other_lane, Some(&json!(id)));
                // A lane the pool otherwise draws as "(默认)" has real models the
                // router can name; reading them from disk costs nothing per call.
                let model_options = multicc_core::lane_models::native_line_models(
                    root, home, other_lane, id, now as f64,
                );
                vec![(id.to_owned(), name, row_model, model_options, official)]
            }
        };
        for (at, (line_id, provider_name, model, model_options, is_official)) in
            lines.into_iter().enumerate()
        {
            // The row's own index for its first line. Any further line of the
            // row gets one past the selection: every candidate has an index of
            // its own for the candidate table and the verdict that names it.
            let index = if at == 0 {
                idx
            } else {
                let i = next_extra_index;
                next_extra_index += 1;
                i
            };
            if attempted_providers.contains(&line_id) {
                continue;
            }
            let entry =
                limit_entry_for_candidate(&snap_json, home, record_json, &lane, &line_id, now);
            let guard_blocked_reason = quota_guard_blocked_reason(
                &base_guard_config,
                &list,
                &lane,
                &line_id,
                entry.as_ref(),
                now as f64,
            );
            let egress_key = if multicc_core::route_health::has_cooling_egress(Some(root), now) {
                list.iter()
                    .find(|p| p["id"].as_str() == Some(&line_id))
                    .map(|p| crate::ws_chat_native::network_guard::quick_egress_key(&lane, p))
                    .or_else(|| {
                        Some(crate::ws_chat_native::network_guard::quick_egress_key(
                            &lane,
                            &Value::Null,
                        ))
                    })
            } else {
                None
            };
            let route_health_sig = multicc_core::route_health::evaluate_route_with_egress(
                Some(root),
                &lane,
                &line_id,
                None,
                egress_key.as_deref(),
                now,
            );
            let mut pool_models: Vec<String> = model.iter().cloned().collect();
            pool_models.extend(model_options.iter().cloned());
            let blocked_models = multicc_core::route_health::blocked_models(
                Some(root),
                &lane,
                &line_id,
                &pool_models,
                now,
            );
            let billing_hint = list
                .iter()
                .find(|p| p["id"] == line_id && p["appType"] == lane)
                .and_then(multicc_core::smart_routing::provider_billing_hint);
            smart_cands.push(multicc_core::smart_routing::SmartCandidateInput {
                index,
                cli: lane.clone(),
                provider_id: line_id,
                provider_name,
                enabled: true,
                model,
                model_options,
                auto_model: row["autoModel"] == true,
                effort: row["effort"].as_str().map(ToOwned::to_owned),
                priority: row["priority"].as_i64().unwrap_or(idx as i64 + 1),
                is_official,
                billing_hint,
                cli_available: true,
                limit_entry: entry,
                guard_blocked_reason,
                in_flight_turns: 0,
                claude_workflow: row["claudeWorkflow"].as_bool(),
                route_health: Some(route_health_sig),
                blocked_models,
            });
        }
    }
    (notes, smart_cands)
}

pub(super) async fn prepare_smart_verdict(
    app: &crate::app::App,
    record: &Value,
    selection: &Value,
    attempted: &[String],
) -> Option<multicc_core::smart_routing::ExternalVerdict> {
    let routing = selection.get("routing")?;
    let smart = routing["provider"].as_str() == Some("smart")
        || routing["tiering"].as_str() == Some("intelligence");
    if !smart {
        return None;
    }
    let root = &app.data_root;
    let evaluator = routing["evaluator"].as_str().unwrap_or_else(|| {
        if routing["gateway"].is_string() || routing["endpoint"].is_string() {
            "jev"
        } else {
            "aux"
        }
    });
    if !matches!(evaluator, "aux" | "jev") {
        return None;
    }
    let prompt_text = record["lastPromptText"]
        .as_str()
        .or_else(|| record["promptText"].as_str())
        .unwrap_or("");
    if prompt_text.trim().is_empty() {
        return None;
    }
    let (context_tokens, turn_count) = session_eval_meta(record);
    let session_tier = last_route_tier(record);
    let tier_nudge = if attempted.is_empty() {
        multicc_core::smart_routing::TierNudge::parse(record["smartTierNudge"].as_str())
    } else {
        None
    };
    let custom_rules = routing["customRules"]
        .as_str()
        .and_then(multicc_core::smart_routing::clean_custom_rules);
    let previous_failed = !attempted.is_empty();
    // 门控：免评估 / 继承上次档位 / 送 Aux。判定单元是「会话状态 × 当前消息」，
    // 同时透传 tier_nudge（升/降档必重评）与 custom_rules（首轮有规则不被寒暄词表截断）。
    let gate_probe = multicc_core::smart_routing::TaskEvalInput {
        text: prompt_text.to_string(),
        context_tokens,
        turn_count,
        previous_failed,
        tier_nudge,
        custom_rules: custom_rules.clone(),
        ..Default::default()
    };
    match multicc_core::smart_routing::aux_gate(&gate_probe, session_tier) {
        multicc_core::smart_routing::AuxGate::Skip => return None,
        multicc_core::smart_routing::AuxGate::Inherit => {
            return session_tier.map(multicc_core::smart_routing::inherited_verdict)
        }
        multicc_core::smart_routing::AuxGate::Eval => {}
    }

    // 若在 24h 缓存保护窗口内且未触发升/降档、重试、线路冷却或显式高强度/纠错升级，跳过 Aux 调用保护缓存与延迟
    let reeval_interval = routing["reevalIntervalMs"]
        .as_f64()
        .filter(|n| n.is_finite() && *n >= 0.0)
        .unwrap_or(multicc_core::auto_provider_config::DEFAULT_SMART_REEVAL_INTERVAL_MS as f64);
    if attempted.is_empty() && reeval_interval > 0.0 && tier_nudge.is_none() {
        if let Some(ts) = record["autoProviderLastRoute"]["lastActiveAt"]
            .as_f64()
            .or_else(|| record["autoProviderLastRoute"]["decidedAt"].as_f64())
            .filter(|n| n.is_finite() && *n > 0.0)
        {
            let now = auth_runtime::now_ms();
            let idle = now - ts;
            if idle >= -600_000.0 && idle < reeval_interval {
                let locked_pid = record["autoProviderLastRoute"]["providerId"]
                    .as_str()
                    .unwrap_or("");
                let locked_model = record["autoProviderLastRoute"]["model"].as_str();
                let lock_cooling = !locked_pid.is_empty()
                    && multicc_core::route_health::evaluate_route(
                        Some(root),
                        "claude",
                        locked_pid,
                        locked_model,
                        now,
                    )
                    .state
                        == "cooling_down";
                if !multicc_core::smart_routing::should_break_cache_lock(
                    prompt_text,
                    turn_count.max(1),
                    tier_nudge,
                    lock_cooling,
                ) {
                    return None;
                }
            }
        }
    }
    let session_id = record["id"].as_str();
    if evaluator == "jev" {
        return Some(
            crate::app::auto_provider_routing::evaluate(app, routing, prompt_text, session_id)
                .await,
        );
    }
    let timeout_ms = routing["auxTimeoutMs"]
        .as_u64()
        .unwrap_or(multicc_core::smart_routing::DEFAULT_AUX_EVAL_TIMEOUT_MS);
    let preference =
        multicc_core::smart_routing::SmartPreference::parse(routing["preference"].as_str());
    let allow_auto_effort = routing["allowAutoEffort"] != false;
    let root_for_health = root.to_path_buf();
    let home_for_health = app.home_dir.clone();
    let selection_for_aux = selection.clone();
    let record_for_aux = record.clone();
    let line_policy = claude_pool_line_policy(attempted);
    let logins = local_logins(root).await.ok()?;
    let (health_notes, candidate_catalog) = tokio::task::spawn_blocking(move || {
        let now = auth_runtime::now_ms();
        let (notes, smart_cands) = build_smart_candidates_for_pool(
            &root_for_health,
            &home_for_health,
            &record_for_aux,
            &selection_for_aux,
            &logins,
            "claude",
            false,
            // `LinePolicy` excludes already-attempted lines consistently across
            // both the Aux candidate table and `choose`.
            &[],
            &[],
        );
        let specs = multicc_core::smart_routing::build_aux_candidate_specs(
            &smart_cands,
            &line_policy,
            now,
            5.0 * 60_000.0,
            allow_auto_effort,
        );
        (notes, specs)
    })
    .await
    .unwrap_or_default();
    let eval_input = multicc_core::smart_routing::TaskEvalInput {
        text: prompt_text.to_string(),
        context_tokens,
        turn_count,
        previous_failed,
        route_health_notes: health_notes,
        candidate_catalog,
        preference: Some(preference),
        custom_rules,
        tier_nudge,
        previous_turn: last_route_turn(record),
        ..Default::default()
    };
    crate::app::smart_eval::evaluate_for_smart(
        root,
        &app.home_dir,
        session_id,
        &eval_input,
        evaluator,
        timeout_ms,
    )
    .await
}

/// The line the claude-lane pool sticks to: the last route's, while the pool
/// that produced it is still the session's selection.
pub(super) fn claude_pool_sticky<'a>(record: &'a Value, selection: &Value) -> Option<&'a str> {
    record["autoProviderLastRoute"]["providerId"]
        .as_str()
        .filter(|_| {
            selection["sticky"] == true
                && multicc_core::auto_provider_selection_key::keys_match(
                    record["autoProviderLastRoute"]["selectionKey"].as_str(),
                    &record["providerSelection"],
                )
        })
}

/// Line rules for the claude-lane pool. `prepare_smart_verdict` builds the Aux
/// table from it and `choose` picks with it, so the two cannot drift apart.
pub(super) fn claude_pool_line_policy(
    attempted: &[String],
) -> multicc_core::smart_routing::LinePolicy {
    multicc_core::smart_routing::LinePolicy {
        home_cli: "claude".to_string(),
        allow_cross_cli: false,
        background_active: false,
        attempted_provider_ids: attempted.to_vec(),
    }
}

pub(super) fn choose(
    root: &Path,
    home: &Path,
    record: &Value,
    selection: &Value,
    external_verdict: Option<multicc_core::smart_routing::ExternalVerdict>,
    attempted: &[String],
) -> Result<Option<Provider>, String> {
    let list = stored_catalog(root)?.unwrap_or_default();
    let now_for_guard = auth_runtime::now_ms() as f64;
    let base_guard_config = load_base_quota_guard_config(root, now_for_guard);
    let limits_file = root.join("provider-limit-cache.db");
    let entries = if limits_file
        .try_exists()
        .map_err(|_| "provider_limit_unavailable")?
    {
        provider_limit_store::Store::open_existing(&limits_file)?.snapshot()?
    } else {
        V::Null
    };
    let mut providers: Vec<Option<Provider>> = Vec::new();
    let mut provider_names_list: Vec<String> = Vec::new();
    let mut provider_official_flags: Vec<bool> = Vec::new();
    let mut candidates = Vec::new();
    for (index, row) in selection["candidates"]
        .as_array()
        .expect("normalized selection")
        .iter()
        .enumerate()
    {
        if row["enabled"] == false {
            continue;
        }
        let id = row["providerId"].as_str().expect("normalized provider id");
        let Ok(Some(config)) = lookup_claude_provider(root, home, &list, id) else {
            continue;
        };
        let Ok(mut provider_opt) = Provider::configured_claude(
            config.clone(),
            id.to_owned(),
            row["model"].as_str().map(ToOwned::to_owned),
            home,
            root,
        ) else {
            continue;
        };
        let resolved_model = if let Some(provider) = provider_opt.as_mut() {
            provider.claude_workflow = row["claudeWorkflow"]
                .as_bool()
                .or((row["effort"] == "ultracode").then_some(true));
            provider.effort = (if row["effort"] == "ultracode" {
                multicc_core::cli_capability::legacy_claude_effort(
                    provider.model.as_deref().unwrap_or(""),
                )
            } else {
                row["effort"].as_str()
            })
            .filter(|level| {
                multicc_core::cli_capability::supports_effort(
                    "claude",
                    provider.model.as_deref().unwrap_or(""),
                    level,
                )
            })
            .map(str::to_owned);
            provider.model.clone()
        } else {
            row["model"].as_str().map(ToOwned::to_owned)
        };
        let display_name = provider_opt
            .as_ref()
            .map(|p| p.name.clone())
            .unwrap_or_else(|| config["name"].as_str().unwrap_or(id).to_owned());
        let is_official = provider_opt.as_ref().is_none_or(|p| {
            p.provider["isOfficial"] == true || p.provider["builtinOfficial"] == true
        });
        let key = format!("claude:{id}");
        let entry = entries.get("entries").and_then(|entries| entries.get(&key));
        let entry_serde = entry.map(js::to_serde);
        let facts =
            json!({"entry":entry_serde,"model":resolved_model,"now":auth_runtime::now_ms()});
        let limit: Value =
            serde_json::from_str(&auto_provider_policy::limit_state(&facts.to_string())?)
                .map_err(|_| "provider_limit_unavailable")?;
        let guard_reason = quota_guard_blocked_reason(
            &base_guard_config,
            &list,
            "claude",
            id,
            entry_serde.as_ref(),
            now_for_guard,
        );
        let mut candidate = row.clone();
        candidate["index"] = json!(index);
        candidate["model"] = json!(resolved_model);
        if let Some(reason) = guard_reason {
            candidate["limitState"] = json!("exhausted");
            candidate["limitReason"] = json!(reason);
        } else {
            candidate["limitState"] = limit["state"].clone();
            candidate["limitReason"] = limit["reason"].clone();
        }
        candidate["usedPercent"] = limit["usedPercent"].clone();
        providers.push(provider_opt);
        provider_names_list.push(display_name);
        provider_official_flags.push(is_official);
        candidates.push(candidate);
    }
    let smart = selection["routing"]["provider"] == "smart"
        || selection["routing"]["tiering"] == "intelligence";
    let sticky = claude_pool_sticky(record, selection);
    if smart {
        let now = auth_runtime::now_ms() as f64;
        let prompt_text = record["lastPromptText"]
            .as_str()
            .or_else(|| record["promptText"].as_str())
            .unwrap_or("");
        let (context_tokens, turn_count) = session_eval_meta(record);
        let reeval_interval = selection["routing"]["reevalIntervalMs"]
            .as_f64()
            .filter(|n| n.is_finite() && *n >= 0.0)
            .unwrap_or(multicc_core::auto_provider_config::DEFAULT_SMART_REEVAL_INTERVAL_MS as f64);
        // 一次性的升/降档提示只在第一轮生效：它是个明确的「现在重新判一次」，
        // 必须破掉缓存锁；重试轮次已经由失败信号自己升档，不再叠加。
        let tier_nudge = if attempted.is_empty() {
            multicc_core::smart_routing::TierNudge::parse(record["smartTierNudge"].as_str())
        } else {
            None
        };
        // 缓存保留期内（默认 24 小时）：若上次智能线路仍健康且未接近耗尽，直接复用以保护 Prompt Cache
        if attempted.is_empty() && reeval_interval > 0.0 && tier_nudge.is_none() {
            if let Some(last_id) = sticky {
                let last_active = record["autoProviderLastRoute"]["lastActiveAt"]
                    .as_f64()
                    .or_else(|| record["autoProviderLastRoute"]["decidedAt"].as_f64())
                    .filter(|n| n.is_finite() && *n > 0.0);
                if let Some(ts) = last_active {
                    let idle = now - ts;
                    if idle >= -600_000.0 && idle < reeval_interval {
                        let locked_model = record["autoProviderLastRoute"]["model"].as_str();
                        let lock_cooling = multicc_core::route_health::evaluate_route(
                            Some(root),
                            "claude",
                            last_id,
                            locked_model,
                            now,
                        )
                        .state
                            == "cooling_down";
                        let break_lock = multicc_core::smart_routing::should_break_cache_lock(
                            prompt_text,
                            turn_count.max(1),
                            tier_nudge,
                            lock_cooling,
                        );
                        if !break_lock {
                            if let Some(pos) = candidates.iter().position(|c| {
                                c["providerId"].as_str() == Some(last_id)
                                    && c["limitState"] != "exhausted"
                                    && c["usedPercent"].as_f64().is_none_or(|u| {
                                        u < auto_provider_policy::NEAR_LIMIT_PERCENT
                                    })
                            }) {
                                let mut reused = providers
                                    .into_iter()
                                    .nth(pos)
                                    .ok_or_else(|| "provider_selection_failed".to_string())?;
                                if let Some(reused) = reused.as_mut() {
                                    if let Some(m) =
                                        record["autoProviderLastRoute"]["model"].as_str()
                                    {
                                        if !m.is_empty() {
                                            reused.model = Some(m.to_string());
                                        }
                                    }
                                    let cached_model = reused.model.clone();
                                    let cached_name = reused.name.clone();
                                    let cached_id = reused.id.clone();
                                    let locked_tier = last_route_tier(record);
                                    let cached_trace = json!({
                                        "version": 1,
                                        "request": {
                                            "homeCli": "claude",
                                            "preference": selection["routing"]["preference"].as_str().unwrap_or("balanced"),
                                            "sticky": selection["sticky"] == true,
                                            "stickyProviderId": last_id,
                                            "lockedModel": cached_model,
                                            "reevalIntervalMs": reeval_interval,
                                            "idleMs": idle.max(0.0).round(),
                                            "promptText": multicc_core::smart_routing::clip_trace_text(prompt_text, 2400),
                                            "candidateCount": candidates.len(),
                                        },
                                        "evaluator": {
                                            "ok": true,
                                            "evaluator": "cache",
                                            "model": Value::Null,
                                            "cacheHit": true,
                                        },
                                        "response": {
                                            "decisionMode": "cache_locked",
                                            "aiDirectPicked": false,
                                            "demand": {
                                                "tier": locked_tier.map(|t| t.as_str()),
                                                "tierLabel": locked_tier.map(|t| t.zh_label()),
                                                "domain": Value::Null,
                                                "complexity": Value::Null,
                                                "requiredScore": locked_tier.map(|t| t.required_score()),
                                                "confidence": Value::Null,
                                                "source": "cache",
                                                "reason": "缓存保护期内直接复用上次线路以保留 Prompt Cache",
                                                "effortHint": Value::Null,
                                                "escalatedByRetry": false,
                                            },
                                            "chosen": {
                                                "candidateIndex": pos,
                                                "cli": "claude",
                                                "providerId": cached_id,
                                                "providerName": cached_name,
                                                "model": cached_model,
                                                "reason": "缓存保护期内直接复用上次线路",
                                            },
                                            "alternatives": [],
                                            "skipped": [],
                                            "healthNotes": [],
                                            "reasonSummary": format!(
                                                "缓存锁复用 · 距上次活跃 {:.0}s（保护窗 {:.0}s）→ {}",
                                                idle.max(0.0) / 1000.0,
                                                reeval_interval / 1000.0,
                                                cached_name
                                            ),
                                        },
                                    });
                                    reused.smart_route = Some(SmartRouteMeta {
                                        tier: None,
                                        preferred_tier: None,
                                        routing: json!({
                                            "source": "smart_cached",
                                            "evaluatorSource": "cache",
                                            "evaluatorModel": null,
                                            "tier": null,
                                            "tierLabel": null,
                                            "evalReason": null,
                                            "fallbackReason": null,
                                            "reasonCode": null,
                                            "prevProviderName": null,
                                            "latencyMs": null,
                                            "cacheLocked": true,
                                            "trace": cached_trace,
                                        }),
                                    });
                                }
                                return Ok(reused);
                            }
                        }
                    }
                }
            }
        }
        let smart_candidates: Vec<multicc_core::smart_routing::SmartCandidateInput> = candidates
            .iter()
            .enumerate()
            .map(|(idx, c)| {
                let id = c["providerId"].as_str().unwrap_or("").to_string();
                let key = format!("claude:{id}");
                let entry = entries
                    .get("entries")
                    .and_then(|map| map.get(&key))
                    .map(js::to_serde);
                if let Some(ref e) = entry {
                    multicc_core::route_health::sync_limit_entry(Some(root), "claude", &id, e, now);
                }
                let model_opt = c["model"].as_str().map(ToOwned::to_owned);
                let egress_key = if multicc_core::route_health::has_cooling_egress(Some(root), now)
                {
                    let row = providers
                        .get(idx)
                        .and_then(|p| p.as_ref())
                        .map(|p| &p.provider)
                        .unwrap_or(&Value::Null);
                    Some(crate::ws_chat_native::network_guard::quick_egress_key(
                        "claude", row,
                    ))
                } else {
                    None
                };
                // 线路级信号只看 provider/CLI/共享出口层（model=None）；型号级阻断落到
                // blocked_models，默认型号坏掉不会牵连整条线路。
                let route_health_sig = multicc_core::route_health::evaluate_route_with_egress(
                    Some(root),
                    "claude",
                    &id,
                    None,
                    egress_key.as_deref(),
                    now,
                );
                let models: Vec<String> = providers
                    .get(idx)
                    .and_then(|p| p.as_ref())
                    .map(collect_provider_models)
                    .unwrap_or_default();
                let mut pool_models: Vec<String> = model_opt.iter().cloned().collect();
                pool_models.extend(models.iter().cloned());
                let blocked_models = multicc_core::route_health::blocked_models(
                    Some(root),
                    "claude",
                    &id,
                    &pool_models,
                    now,
                );
                multicc_core::smart_routing::SmartCandidateInput {
                    index: idx,
                    cli: "claude".to_string(),
                    provider_id: id.clone(),
                    provider_name: provider_names_list.get(idx).cloned().unwrap_or(id),
                    enabled: true,
                    model: model_opt,
                    model_options: models,
                    auto_model: c["autoModel"] == true,
                    effort: c["effort"].as_str().map(ToOwned::to_owned),
                    priority: c["priority"].as_i64().unwrap_or(idx as i64 + 1),
                    is_official: provider_official_flags.get(idx).copied().unwrap_or(false),
                    billing_hint: providers.get(idx).and_then(Option::as_ref).and_then(|p| {
                        multicc_core::smart_routing::provider_billing_hint(&p.provider)
                    }),
                    cli_available: true,
                    limit_entry: entry,
                    guard_blocked_reason: (c["limitState"] == "exhausted")
                        .then(|| c["limitReason"].as_str().unwrap_or("exhausted").to_string()),
                    in_flight_turns: 0,
                    claude_workflow: c["claudeWorkflow"].as_bool(),
                    route_health: Some(route_health_sig),
                    blocked_models,
                }
            })
            .collect();
        let health_notes: Vec<String> = smart_candidates
            .iter()
            .filter_map(|c| c.route_health.as_ref().and_then(|h| h.context_note.clone()))
            .collect();
        let evaluator_model = external_verdict
            .as_ref()
            .and_then(|v| v.evaluator_model.clone());
        let jev_meta = external_verdict
            .as_ref()
            .filter(|v| v.source.as_deref() == Some("jev") && v.ok)
            .map(|v| (v.tier_index, v.tier_count, v.code.clone()));
        let line_policy = claude_pool_line_policy(attempted);
        let req = multicc_core::smart_routing::SmartSelectRequest {
            home_cli: line_policy.home_cli.clone(),
            now_ms: now,
            stale_after_ms: 5.0 * 60_000.0,
            task: multicc_core::smart_routing::TaskEvalInput {
                text: prompt_text.to_string(),
                context_tokens,
                turn_count,
                previous_failed: !attempted.is_empty(),
                external_verdict,
                route_health_notes: health_notes,
                tier_nudge,
                previous_turn: last_route_turn(record),
                custom_rules: selection["routing"]["customRules"]
                    .as_str()
                    .and_then(multicc_core::smart_routing::clean_custom_rules),
                ..Default::default()
            },
            candidates: smart_candidates,
            attempted_provider_ids: line_policy.attempted_provider_ids,
            sticky_cli: Some("claude".to_string()),
            sticky_provider_id: sticky.map(ToOwned::to_owned),
            sticky: selection["sticky"] == true,
            prefer_max_quota: selection["preferMaxQuota"] != false,
            allow_auto_effort: selection["routing"]["allowAutoEffort"] != false,
            allow_cross_cli: line_policy.allow_cross_cli,
            background_active: line_policy.background_active,
            preference: multicc_core::smart_routing::SmartPreference::parse(
                selection["routing"]["preference"].as_str(),
            ),
            sticky_hysteresis: multicc_core::smart_routing::DEFAULT_STICKY_HYSTERESIS,
            cross_cli_penalty: multicc_core::smart_routing::DEFAULT_CROSS_CLI_PENALTY,
        };
        let result = multicc_core::smart_routing::select_best(&req);
        let trace = multicc_core::smart_routing::build_routing_trace(
            &req,
            &result,
            selection["routing"]["customRules"].as_str(),
        );
        let picked = result.chosen.ok_or("AUTO_PROVIDER_POOL_EXHAUSTED")?;
        let mut provider = providers
            .into_iter()
            .nth(picked.candidate_index)
            .ok_or_else(|| "provider_selection_failed".to_string())?;
        if let Some(provider) = provider.as_mut() {
            if let Some(model) = picked.model {
                provider.model = Some(model);
            }
            if let Some(effort) = picked.effort {
                provider.effort = Some(effort);
            }
            let tier_str = result.demand.tier.as_str().to_owned();
            let effective_eval_model = matches!(result.demand.source.as_str(), "aux" | "hybrid")
                .then_some(evaluator_model)
                .flatten();
            let mut routing = json!({
                "source": "smart",
                "evaluatorSource": result.demand.source,
                "evaluatorModel": effective_eval_model,
                "tier": tier_str,
                "tierLabel": result.demand.tier.zh_label(),
                "evalReason": result.demand.reason,
                "fallbackReason": result.demand.fallback_reason,
                "reasonCode": null,
                "prevProviderName": null,
                "latencyMs": result.demand.latency_ms,
                "cacheLocked": false,
                "reasonSummary": result.reason_summary,
                "trace": trace,
            });
            if let Some((tier_index, tier_count, code)) = jev_meta {
                if let Some(obj) = routing.as_object_mut() {
                    if let Some(idx) = tier_index {
                        obj.insert("tierIndex".into(), json!(idx));
                    }
                    if let Some(cnt) = tier_count {
                        obj.insert("tierCount".into(), json!(cnt));
                    }
                    if let Some(code) = code {
                        obj.insert("code".into(), json!(code));
                    }
                }
            }
            provider.smart_route = Some(SmartRouteMeta {
                tier: Some(tier_str.clone()),
                preferred_tier: Some(tier_str),
                routing,
            });
        }
        return Ok(provider);
    }
    let args = json!({"candidates":candidates,"attempted":attempted,"stickyProviderId":sticky,
        "preferCli":"claude","byQuota":selection["preferMaxQuota"]});
    let chosen: Value =
        serde_json::from_str(&auto_provider_policy::choose_candidate(&args.to_string())?)
            .map_err(|_| "provider_selection_failed")?;
    let index = chosen["candidate"]
        .as_u64()
        .ok_or("AUTO_PROVIDER_POOL_EXHAUSTED")? as usize;
    providers
        .into_iter()
        .nth(index)
        .ok_or_else(|| "provider_selection_failed".into())
}

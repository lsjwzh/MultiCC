use super::*;

// ── selection validation ────────────────────────────────────────────────────

pub(super) fn ok_selection(value: Value) -> Value {
    let mut object = Map::new();
    object.insert("ok".to_string(), Value::Bool(true));
    object.insert("value".to_string(), value);
    object.insert("error".to_string(), Value::Null);
    object.insert("code".to_string(), Value::Null);
    Value::Object(object)
}

pub(super) fn selected_protocol(declared: &str, derived: Option<String>) -> String {
    if !declared.is_empty() {
        declared.to_string()
    } else {
        derived.unwrap_or_else(|| "anthropic".to_string())
    }
}

// Cosmetic provenance for the run-config pill: which local preset the user
// saved this pool from. It stays outside the routing policy — a malformed
// value is ignored instead of rejecting an otherwise valid pool, so records
// written by older or newer peers keep validating.
pub(super) fn preset_provenance(input: &Value) -> Option<String> {
    let Some(Value::String(text)) = get(input, "presetId") else {
        return None;
    };
    let text = js_trim(text);
    if text.is_empty() || text.chars().count() > MAX_PRESET_ID {
        return None;
    }
    Some(text.to_string())
}

pub(super) fn run_selection(
    facts: Facts,
    input: Value,
    options: Option<&Value>,
    flags: Flags,
    answers: Vec<Value>,
) -> Result<Value, Pending> {
    if input.is_null() || value_is_empty_string(Some(&input)) {
        return Ok(ok_null());
    }
    if truthy(&input) && value_is(get(&input, "mode"), &Value::String("manual".to_string())) {
        return Ok(ok_null());
    }
    if !truthy(&input)
        || !is_js_object(&input)
        || !value_is(get(&input, "mode"), &Value::String("auto".to_string()))
    {
        return Ok(fail(
            "providerSelection must be null/manual or an Auto Provider object".to_string(),
        ));
    }
    if let Some(version) = get(&input, "version") {
        if !version.is_null() && !value_is(Some(version), &json!(1)) {
            return Ok(fail("unsupported providerSelection version".to_string()));
        }
    }
    let declared_protocol = js_trim(&js_string_or_empty(get(&input, "protocol"))).to_string();
    if !declared_protocol.is_empty() && !PROTOCOLS.contains(&declared_protocol.as_str()) {
        return Ok(fail_with_code(
            "invalid Auto Provider protocol".to_string(),
            "invalid_provider_protocol",
        ));
    }
    let is_smart_input = get(&input, "routing")
        .filter(|v| is_js_object(v))
        .is_some_and(|r| {
            let p = js_trim(&js_string_or_empty(get(r, "provider"))).to_lowercase();
            let t = js_trim(&js_string_or_empty(get(r, "tiering"))).to_lowercase();
            p == "smart" || t == "intelligence"
        });
    // 智能池不设条数上限：候选数就是单轮 failover 预算，池子多大由用户自己
    // 权衡（2026-12-08 去掉 MAX_SMART_CANDIDATES=32）；非智能池维持 12。
    let candidates_value = get(&input, "candidates");
    let candidates_len = array_length(candidates_value);
    if candidates_value.is_none_or(|value| !value.is_array())
        || candidates_len < 2
        || (!is_smart_input && candidates_len > MAX_CANDIDATES)
    {
        let requirement = if is_smart_input {
            "Auto Provider requires at least 2 candidates".to_string()
        } else {
            format!("Auto Provider requires 2-{MAX_CANDIDATES} candidates")
        };
        return Ok(fail_with_code(requirement, "invalid_provider_candidates"));
    }
    let mut candidates_input = candidates_value
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    // 智能池超过 priority 上限（100）时按池内顺序保留前 100 条，而不是整个拒绝
    //（2026-12-08 用户裁决：「不用拒绝，取前 100」）。非智能池上限 12，到不了这里。
    // priority 缺省按行号填，截断后 1..=100 恒成立。
    if is_smart_input && candidates_input.len() > MAX_CANDIDATE_PRIORITY {
        candidates_input.truncate(MAX_CANDIDATE_PRIORITY);
    }
    let allow_cross_trust = value_is(get(&input, "allowCrossTrust"), &Value::Bool(true));
    let cross_cli = candidates_input.iter().any(|raw| {
        truthy(raw)
            && is_js_object(raw)
            && get(raw, "cli")
                .is_some_and(|cli| !cli.is_null() && !value_is_empty_string(Some(cli)))
    });
    let home_cli = match options.and_then(|options| get(options, "cli")) {
        Some(value) if truthy(value) => Some(js_string(value)),
        _ => None,
    };
    let mut run = Run {
        facts,
        flags,
        answers,
        probe_seq: 0,
        catalogs: HashMap::new(),
        home_cli: home_cli.clone(),
    };
    // A single-lane pool resolves its catalog once, before the first candidate
    // is looked at — even if that candidate is rejected before the lookup.
    if !cross_cli {
        run.lane_catalog(None)?;
    }
    let mut candidates: Vec<Value> = Vec::with_capacity(candidates_len);
    let mut ids: Vec<String> = Vec::new();
    let mut trust_domains: HashSet<&'static str> = HashSet::new();
    let mut lane_protocols: HashMap<String, String> = HashMap::new();
    let mut pool_protocols: Vec<String> = Vec::new();
    let mut derived_protocol: Option<String> = None;
    for (index, raw) in candidates_input.iter().enumerate() {
        let display_index = index + 1;
        let mut raw = raw.clone();
        if cross_cli && truthy(&raw) && is_js_object(&raw) {
            let cli_missing = match get(&raw, "cli") {
                None => true,
                Some(value) => value.is_null() || value_is_empty_string(Some(value)),
            };
            if cli_missing {
                let usable_home = home_cli
                    .as_deref()
                    .filter(|text| AUTO_CLIS.contains(text))
                    .map(str::to_string);
                let Some(usable_home) = usable_home else {
                    return Ok(fail_with_code(
                        format!("candidate {display_index} must name its cli in a cross-CLI pool"),
                        "invalid_provider_candidate",
                    ));
                };
                if let Some(object) = raw.as_object_mut() {
                    object.insert("cli".to_string(), Value::String(usable_home));
                }
            }
        }
        let context = CandidateContext {
            protocol: if declared_protocol.is_empty() {
                None
            } else {
                Some(declared_protocol.as_str())
            },
            home_cli: home_cli.as_deref(),
            cross_cli,
        };
        let mut outcome = validate_candidate(&mut run, &raw, index, &context)?;
        if !outcome.ok {
            return Ok(outcome.value);
        }
        let lane = outcome.value["cli"].as_str().or(context.home_cli);
        let claude = matches!(lane, None | Some("claude" | "claude-exp"));
        let legacy = claude && raw["effort"] == "ultracode";
        if let Some(flag) = raw.get("claudeWorkflow") {
            if !flag.is_boolean() || !claude {
                return Ok(fail_with_code(
                    format!("candidate {display_index} has an invalid workflow"),
                    "invalid_provider_candidate",
                ));
            }
            outcome.value["claudeWorkflow"] = flag.clone();
        } else if legacy {
            outcome.value["claudeWorkflow"] = json!(true);
        }
        if let Some(value) = raw.get("effort").filter(|v| !v.is_null() && *v != "") {
            let model = outcome.value["model"].as_str().unwrap_or("");
            let level = if legacy {
                crate::cli_capability::legacy_claude_effort(model)
            } else {
                Some(value.as_str().unwrap_or("").trim())
            };
            let lane = outcome.value["cli"].as_str().or(context.home_cli);
            let valid = level.is_none_or(|level| {
                !level.is_empty()
                    && (level == "auto"
                        || match lane {
                            Some(cli) => crate::cli_capability::supports_effort(cli, model, level),
                            // 旧式单 CLI 池在无会话信息的存储读模型中没有车道。
                            None => crate::cli_capability::effort_catalog()
                                .efforts
                                .values()
                                .any(|s| s.levels_for_model(model).iter().any(|v| v == level)),
                        })
            });
            if !valid {
                return Ok(fail_with_code(
                    format!("candidate {display_index} has an invalid effort"),
                    "invalid_provider_candidate",
                ));
            }
            if let Some(level) = level {
                outcome.value["effort"] = json!(level);
            }
        }
        if declared_protocol.is_empty()
            && derived_protocol.is_none()
            && truthy_opt(get(&outcome.value, "enabled"))
            && outcome.protocol.is_some()
        {
            derived_protocol = outcome.protocol.clone();
        }
        let candidate_cli = match get(&outcome.value, "cli") {
            Some(Value::String(text)) => Some(text.clone()),
            _ => None,
        };
        let provider_id = js_string(get(&outcome.value, "providerId").unwrap_or(&Value::Null));
        let key = format!(
            "{}\n{}",
            candidate_cli.clone().unwrap_or_default(),
            provider_id
        );
        if ids.contains(&key) {
            return Ok(fail_with_code(
                format!("provider {provider_id} appears more than once"),
                "duplicate_provider_candidate",
            ));
        }
        ids.push(key);
        if let Some(protocol) = outcome.protocol.clone() {
            if !pool_protocols.contains(&protocol) {
                pool_protocols.push(protocol.clone());
            }
            let lane = candidate_cli
                .clone()
                .filter(|text| !text.is_empty())
                .or_else(|| home_cli.clone());
            let is_multi = lane
                .as_deref()
                .is_some_and(|text| MULTI_PROTOCOL_CLIS.contains(&text));
            let lane_key = lane.clone().unwrap_or_default();
            if !is_multi {
                if let Some(previous) = lane_protocols.get(&lane_key) {
                    if previous != &protocol {
                        return Ok(fail_with_code(
                            format!(
                                "candidates on {} mix protocols",
                                lane_label(lane.as_deref())
                            ),
                            "provider_protocol_mismatch",
                        ));
                    }
                }
            }
            lane_protocols.insert(lane_key, protocol);
        }
        let is_enabled = truthy_opt(get(&outcome.value, "enabled"));
        candidates.push(outcome.value);
        if is_enabled {
            if let Some(trust_domain) = outcome.trust_domain {
                trust_domains.insert(trust_domain);
            }
        }
    }
    let protocol = selected_protocol(&declared_protocol, derived_protocol);
    if !pool_protocols.is_empty() && !pool_protocols.contains(&protocol) {
        return Ok(fail_with_code(
            format!("no candidate uses {protocol}"),
            "provider_protocol_mismatch",
        ));
    }
    let cli_switch = match get(&input, "cliSwitch") {
        None => "failover".to_string(),
        Some(value) if value.is_null() || value_is_empty_string(Some(value)) => {
            "failover".to_string()
        }
        Some(value) => js_trim(&js_string(value)).to_lowercase(),
    };
    if !CLI_SWITCH_POLICIES.contains(&cli_switch.as_str()) {
        return Ok(fail("cliSwitch must be failover or routing".to_string()));
    }
    let enabled_count = candidates
        .iter()
        .filter(|candidate| truthy_opt(get(candidate, "enabled")))
        .count();
    if enabled_count < 2 {
        return Ok(fail_with_code(
            "Auto Provider requires at least two enabled candidates".to_string(),
            "insufficient_provider_candidates",
        ));
    }
    // Cross-trust mixing (official + user-managed/shared lines in one pool) is
    // always allowed: normalize `allowCrossTrust` to true whenever the enabled
    // pool spans trust domains so legacy v1 consumers stay consistent.
    let allow_cross_trust = allow_cross_trust || trust_domains.len() > 1;
    // The effective budget is the enabled pool size: a turn keeps switching
    // until every enabled line has tried, whatever legacy `maxAttempts` says
    // (old sessions, presets and clients stored 2..4). Input is still validated
    // as a safe integer between 2 and max(legacy ceiling, pool size) so a
    // malformed caller is told — a stored 3 or 4 with a two-line pool keeps
    // validating even though the normalized value is that pool's count.
    // 智能池跳过这个范围校验：超过 100 的池子在前面已按池内顺序截断，调用方
    // 拿着截断前的条数填 maxAttempts 是合法的；归一化值反正恒等于池子大小。
    let max_attempts_cap = MAX_ATTEMPTS.max(enabled_count);
    let max_attempts = match get(&input, "maxAttempts") {
        None => enabled_count as f64,
        Some(value) if value.is_null() => enabled_count as f64,
        Some(value) => js_number(value),
    };
    if !is_smart_input
        && (!is_safe_integer(max_attempts)
            || max_attempts < 2.0
            || max_attempts > max_attempts_cap as f64)
    {
        return Ok(fail_with_code(
            format!("maxAttempts must be between 2 and {max_attempts_cap}"),
            "invalid_provider_attempt_budget",
        ));
    }
    let max_attempts = enabled_count as i64;
    let routing = validate_routing(&run.facts, get(&input, "routing"), &candidates);
    let routing_value = match routing {
        RoutingOutcome::Failed(error) => return Ok(error),
        RoutingOutcome::Absent => None,
        RoutingOutcome::Value(value) => Some(value),
    };
    let has_auto_model = candidates
        .iter()
        .any(|candidate| truthy_opt(get(candidate, "autoModel")));
    if has_auto_model && routing_value.is_none() {
        return Ok(fail_with_code(
            "automatic model selection requires routing".to_string(),
            "provider_auto_model_requires_routing",
        ));
    }
    let mut value = Map::new();
    value.insert("version".to_string(), json!(1));
    value.insert("mode".to_string(), Value::String("auto".to_string()));
    value.insert("protocol".to_string(), Value::String(protocol));
    value.insert("candidates".to_string(), Value::Array(candidates));
    value.insert("maxAttempts".to_string(), json!(max_attempts));
    value.insert(
        "sticky".to_string(),
        Value::Bool(!value_is(get(&input, "sticky"), &Value::Bool(false))),
    );
    // Quota-first steering, default on: a line with under a fifth of its
    // quota left yields to a roomier one (see auto_provider_policy.rs
    // `by_quota`). Default-true means an existing pool gains the behaviour
    // without a migration; the checkbox exists precisely so it can be turned
    // back off per pool.
    value.insert(
        "preferMaxQuota".to_string(),
        Value::Bool(!value_is(
            get(&input, "preferMaxQuota"),
            &Value::Bool(false),
        )),
    );
    value.insert(
        "allowCrossTrust".to_string(),
        Value::Bool(allow_cross_trust),
    );
    if let Some(preset_id) = preset_provenance(&input) {
        value.insert("presetId".to_string(), Value::String(preset_id));
    }
    if cross_cli {
        value.insert("cliSwitch".to_string(), Value::String(cli_switch));
    }
    if let Some(routing) = routing_value {
        value.insert("routing".to_string(), routing);
    }
    Ok(ok_selection(Value::Object(value)))
}

pub(super) fn lane_label(lane: Option<&str>) -> String {
    lane.map_or_else(|| "null".to_string(), str::to_string)
}

pub fn validate_provider_selection(request: &str) -> Result<String, String> {
    let value: Value = crate::json_lenient::from_str(request).map_err(|error| error.to_string())?;
    let facts = require_facts(&value)?;
    let input = value.get("input").cloned().unwrap_or(Value::Null);
    let options = value.get("options").cloned();
    let flags = flags_from(value.get("providers"));
    let answers = value
        .get("answers")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    match run_selection(facts, input, options.as_ref(), flags, answers) {
        Ok(result) => {
            serde_json::to_string(&json!({ "result": result })).map_err(|error| error.to_string())
        }
        Err(pending) => {
            let mut probe = Map::new();
            probe.insert("index".to_string(), json!(pending.index));
            if let Value::Object(descriptor) = pending.descriptor {
                for (key, value) in descriptor {
                    probe.insert(key, value);
                }
            }
            serde_json::to_string(&json!({ "probe": probe })).map_err(|error| error.to_string())
        }
    }
}

// ── stored selection helpers ────────────────────────────────────────────────

pub(super) fn normalize_result(request: &str) -> Result<Value, String> {
    let value: Value = crate::json_lenient::from_str(request).map_err(|error| error.to_string())?;
    let facts = require_facts(&value)?;
    let input = value.get("input").cloned().unwrap_or(Value::Null);
    run_selection(
        facts,
        input,
        None,
        Flags {
            usable: false,
            has_provider_supports_cli: false,
            has_model_valid_for_provider: false,
        },
        Vec::new(),
    )
    .map_err(|_| "unexpected callback probe".to_string())
}

pub(super) fn normalize_request(request: &str) -> Result<Option<Value>, String> {
    let result = normalize_result(request)?;
    if truthy_opt(get(&result, "ok")) {
        Ok(get(&result, "value").cloned())
    } else {
        Ok(None)
    }
}

pub fn normalize_stored_provider_selection(request: &str) -> Result<String, String> {
    match normalize_request(request)? {
        Some(selection) => serde_json::to_string(&selection).map_err(|error| error.to_string()),
        None => Ok("null".to_string()),
    }
}

/// Like [`normalize_stored_provider_selection`], but keeps the rejection
/// reason: `{"selection":…,"error":…,"code":…}`. A legitimately cleared input
/// (null or `mode:"manual"`) reports `selection: null` with a null error; a
/// rejected one carries the human-readable cause, so the gateway can answer
/// 400 with e.g. "Auto Provider requires 2-32 candidates" instead of a bare
/// "invalid provider selection".
pub fn normalize_stored_provider_selection_detail(request: &str) -> Result<String, String> {
    let result = normalize_result(request)?;
    let (selection, error, code) = if truthy_opt(get(&result, "ok")) {
        (
            get(&result, "value").cloned().unwrap_or(Value::Null),
            Value::Null,
            Value::Null,
        )
    } else {
        (
            Value::Null,
            get(&result, "error").cloned().unwrap_or(Value::Null),
            get(&result, "code").cloned().unwrap_or(Value::Null),
        )
    };
    serde_json::to_string(&json!({"selection": selection, "error": error, "code": code}))
        .map_err(|error| error.to_string())
}

/// The same normalization, kept as a value for kernels that derive from it
/// (`auto_provider_selection_key`) instead of re-parsing the JSON text.
pub(crate) fn normalize_stored_selection(request: &str) -> Result<Option<Value>, String> {
    normalize_request(request)
}

pub fn provider_selection_dto(request: &str) -> Result<String, String> {
    match normalize_request(request)? {
        Some(selection) => serde_json::to_string(&selection).map_err(|error| error.to_string()),
        None => Ok("null".to_string()),
    }
}

pub(super) fn priority_less_than(left: Option<&Value>, right: Option<&Value>) -> bool {
    // `candidate.priority < primary.priority` — an absent value is `undefined`
    // (NaN in a comparison, so never less), while a stored `null` is 0.
    let Some(left) = left else {
        return false;
    };
    let Some(right) = right else {
        return false;
    };
    let (a, b) = (js_number(left), js_number(right));
    if a.is_nan() || b.is_nan() {
        false
    } else {
        a < b
    }
}

pub fn primary_provider_candidate(request: &str) -> Result<String, String> {
    let value: Value = crate::json_lenient::from_str(request).map_err(|error| error.to_string())?;
    let selection = value.get("selection").cloned().unwrap_or(Value::Null);
    let cli = value.get("cli").cloned().unwrap_or(Value::Null);
    let candidates = get(&selection, "candidates")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut primary: Option<usize> = None;
    for (index, candidate) in candidates.iter().enumerate() {
        if !truthy(candidate) || value_is(get(candidate, "enabled"), &Value::Bool(false)) {
            continue;
        }
        let candidate_cli = get(candidate, "cli");
        if truthy(&cli) && truthy_opt(candidate_cli) && !json_equal(candidate_cli.unwrap(), &cli) {
            continue;
        }
        let replace = match primary {
            None => true,
            Some(current) => priority_less_than(
                get(candidate, "priority"),
                get(&candidates[current], "priority"),
            ),
        };
        if replace {
            primary = Some(index);
        }
    }
    let result = match primary {
        Some(index) => json!(index),
        None => Value::Null,
    };
    serde_json::to_string(&json!({ "index": result })).map_err(|error| error.to_string())
}

pub fn selection_clis(request: &str) -> Result<String, String> {
    let value: Value = crate::json_lenient::from_str(request).map_err(|error| error.to_string())?;
    let selection = value.get("selection").cloned().unwrap_or(Value::Null);
    let candidates = get(&selection, "candidates")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut out: Vec<Value> = Vec::new();
    for candidate in &candidates {
        if !truthy(candidate) {
            continue;
        }
        let Some(cli) = get(candidate, "cli") else {
            continue;
        };
        if !truthy(cli) {
            continue;
        }
        if !includes_value(&out, cli) {
            out.push(cli.clone());
        }
    }
    serde_json::to_string(&Value::Array(out)).map_err(|error| error.to_string())
}

/// The `appType` list a catalog read should ask `listProviders` for.
/// `appTypes` is the raw result of `appTypesForCli`; `hasAppTypesForCli` says
/// whether that callback exists at all.
pub fn catalog_app_types(request: &str) -> Result<String, String> {
    let value: Value = crate::json_lenient::from_str(request).map_err(|error| error.to_string())?;
    let cli = js_string(get(&value, "cli").unwrap_or(&Value::Null));
    let app_type = get(&value, "appType").cloned().unwrap_or(Value::Null);
    let has_app_types_for_cli = value.get("hasAppTypesForCli").is_some_and(truthy);
    let resolved = if has_app_types_for_cli {
        value.get("appTypes").cloned().unwrap_or(Value::Null)
    } else if cli == "opencode" || cli == "zcode" || cli == "builtin" {
        Value::Array(vec![
            Value::String("claude".to_string()),
            Value::String("codex".to_string()),
        ])
    } else if truthy(&app_type) {
        Value::Array(vec![app_type])
    } else {
        Value::Array(Vec::new())
    };
    let list = match resolved {
        Value::Array(items) => {
            let mut deduped: Vec<Value> = Vec::new();
            for item in items {
                if !includes_value(&deduped, &item) {
                    deduped.push(item);
                }
            }
            deduped
        }
        _ => Vec::new(),
    };
    serde_json::to_string(&json!({ "list": list })).map_err(|error| error.to_string())
}

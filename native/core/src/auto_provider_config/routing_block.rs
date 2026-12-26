use super::*;

// ── routing block ──────────────────────────────────────────────────────────

pub(super) enum RoutingOutcome {
    Absent,
    Value(Value),
    Failed(Value),
}

pub(super) fn tier_order_for(
    candidates: &[Value],
    declared: Option<&Value>,
) -> Result<Vec<String>, Value> {
    let mut indexed: Vec<(f64, usize, &Value)> = candidates
        .iter()
        .enumerate()
        .map(|(index, candidate)| {
            let priority = match get(candidate, "priority") {
                Some(value) => js_number(value),
                None => f64::NAN,
            };
            (priority, index, candidate)
        })
        .collect();
    // JavaScript's `sort` keeps the input order when the comparator answers
    // NaN, so an absent priority leaves the candidate where it was.
    indexed.sort_by(|left, right| match (left.0.is_nan(), right.0.is_nan()) {
        (false, false) => left
            .0
            .partial_cmp(&right.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(left.1.cmp(&right.1)),
        _ => left.1.cmp(&right.1),
    });
    let mut derived: Vec<String> = Vec::new();
    for (_, _, candidate) in &indexed {
        if truthy_opt(get(candidate, "enabled")) {
            if let Some(tier) = get(candidate, "tier") {
                if truthy(tier) {
                    let text = js_string(tier);
                    if !derived.contains(&text) {
                        derived.push(text);
                    }
                }
            }
        }
    }
    let present: HashSet<String> = derived.iter().cloned().collect();
    let Some(declared) = declared else {
        return Ok(derived);
    };
    let Some(items) = declared.as_array() else {
        return Ok(derived);
    };
    let mut order: Vec<String> = Vec::new();
    for raw in items {
        let key = match raw {
            Value::Null => String::new(),
            other => js_trim(&js_string(other)).to_string(),
        };
        if !local_regex(TIER_KEY_PATTERN).is_match(&key) {
            return Err(fail_with_code(
                "routing.tiers must be tier keys".to_string(),
                "invalid_provider_routing",
            ));
        }
        if !present.contains(&key) {
            return Err(fail_with_code(
                format!("routing tier {key} is not used by any enabled candidate"),
                "provider_routing_tier_mismatch",
            ));
        }
        if order.contains(&key) {
            return Err(fail_with_code(
                format!("routing tier {key} appears more than once"),
                "invalid_provider_routing",
            ));
        }
        order.push(key);
    }
    if order.len() != derived.len() {
        return Err(fail_with_code(
            "routing.tiers must list every enabled candidate tier".to_string(),
            "provider_routing_tier_mismatch",
        ));
    }
    Ok(order)
}

pub(super) fn validate_routing(
    facts: &Facts,
    input: Option<&Value>,
    candidates: &[Value],
) -> RoutingOutcome {
    let Some(input) = input else {
        return RoutingOutcome::Absent;
    };
    if input.is_null() {
        return RoutingOutcome::Absent;
    }
    if !is_js_object(input) {
        return RoutingOutcome::Failed(fail_with_code(
            "providerSelection.routing must be an object".to_string(),
            "invalid_provider_routing",
        ));
    }
    if let Some(version) = get(input, "version") {
        if !version.is_null() && !value_is(Some(version), &json!(1)) {
            return RoutingOutcome::Failed(fail_with_code(
                "unsupported providerSelection.routing version".to_string(),
                "invalid_provider_routing",
            ));
        }
    }
    let raw_tiering = match get(input, "tiering") {
        None => None,
        Some(value) if value.is_null() || value_is_empty_string(Some(value)) => None,
        Some(value) => Some(js_trim(&js_string(value)).to_lowercase()),
    };
    let raw_provider = js_trim(&js_string_or_empty(get(input, "provider"))).to_lowercase();
    let provider = if !raw_provider.is_empty() {
        raw_provider
    } else if raw_tiering.as_deref() == Some("intelligence") {
        "smart".to_string()
    } else {
        "jev".to_string()
    };
    if !ROUTING_PROVIDERS.contains(&provider.as_str()) {
        return RoutingOutcome::Failed(fail_with_code(
            format!("unsupported routing provider {provider}"),
            "invalid_provider_routing",
        ));
    }
    let tiering = match raw_tiering {
        Some(value) => value,
        None if provider == "smart" => "intelligence".to_string(),
        None => "manual".to_string(),
    };
    if !ROUTING_TIERINGS.contains(&tiering.as_str()) {
        return RoutingOutcome::Failed(fail_with_code(
            "routing.tiering must be manual, price or intelligence".to_string(),
            "invalid_provider_routing",
        ));
    }
    if provider == "smart" || tiering == "intelligence" {
        let preference = match get(input, "preference") {
            None => "balanced".to_string(),
            Some(value) if value.is_null() || value_is_empty_string(Some(value)) => {
                "balanced".to_string()
            }
            Some(value) => js_trim(&js_string(value)).to_lowercase(),
        };
        if !ROUTING_PREFERENCES.contains(&preference.as_str()) {
            return RoutingOutcome::Failed(fail_with_code(
                "routing.preference must be quality, balanced or quota_saver".to_string(),
                "invalid_provider_routing",
            ));
        }
        let allow_auto_effort = !value_is(get(input, "allowAutoEffort"), &Value::Bool(false));
        let reeval_interval_ms = match get(input, "reevalIntervalMs") {
            None => DEFAULT_SMART_REEVAL_INTERVAL_MS as f64,
            Some(value) if value.is_null() => DEFAULT_SMART_REEVAL_INTERVAL_MS as f64,
            Some(value) => js_number(value),
        };
        if !is_safe_integer(reeval_interval_ms)
            || reeval_interval_ms < 0.0
            || reeval_interval_ms > MAX_SMART_REEVAL_INTERVAL_MS as f64
        {
            return RoutingOutcome::Failed(fail_with_code(
                "routing.reevalIntervalMs must be between 0 and 30 days".to_string(),
                "invalid_provider_routing",
            ));
        }
        let on_unknown = match get(input, "onUnknown") {
            None => "strong".to_string(),
            Some(value) if value.is_null() => "strong".to_string(),
            Some(value) => js_trim(&js_string(value)).to_lowercase(),
        };
        if !ROUTING_ON_UNKNOWN.contains(&on_unknown.as_str()) {
            return RoutingOutcome::Failed(fail_with_code(
                "routing.onUnknown must be strong, weak or priority".to_string(),
                "invalid_provider_routing",
            ));
        }
        let has_explicit_gateway =
            get(input, "gateway").is_some_and(truthy) || get(input, "endpoint").is_some_and(truthy);
        let evaluator = match get(input, "evaluator") {
            None => if has_explicit_gateway { "jev" } else { "aux" }.to_string(),
            Some(value) if value.is_null() || value_is_empty_string(Some(value)) => {
                if has_explicit_gateway { "jev" } else { "aux" }.to_string()
            }
            Some(value) => js_trim(&js_string(value)).to_lowercase(),
        };
        if !ROUTING_EVALUATORS.contains(&evaluator.as_str()) {
            return RoutingOutcome::Failed(fail_with_code(
                "routing.evaluator must be aux, local or jev".to_string(),
                "invalid_provider_routing",
            ));
        }
        let aux_timeout_ms = match get(input, "auxTimeoutMs") {
            None => DEFAULT_SMART_AUX_TIMEOUT_MS as f64,
            Some(value) if value.is_null() => DEFAULT_SMART_AUX_TIMEOUT_MS as f64,
            Some(value) => js_number(value),
        };
        if !is_safe_integer(aux_timeout_ms)
            || aux_timeout_ms < MIN_SMART_AUX_TIMEOUT_MS as f64
            || aux_timeout_ms > MAX_SMART_AUX_TIMEOUT_MS as f64
        {
            return RoutingOutcome::Failed(fail_with_code(
                "routing.auxTimeoutMs must be between 500 and 10000 ms".to_string(),
                "invalid_provider_routing",
            ));
        }
        let pool_mode = match get(input, "poolMode") {
            None => None,
            Some(value) if value.is_null() || value_is_empty_string(Some(value)) => None,
            Some(value) => Some(js_trim(&js_string(value)).to_lowercase()),
        };
        if let Some(ref pm) = pool_mode {
            if !ROUTING_POOL_MODES.contains(&pm.as_str()) {
                return RoutingOutcome::Failed(fail_with_code(
                    "routing.poolMode must be exclude or include".to_string(),
                    "invalid_provider_routing",
                ));
            }
        }
        let custom_rules = match get(input, "customRules") {
            None => None,
            Some(value) if value.is_null() => None,
            Some(Value::String(text)) => {
                let text = js_trim(text);
                if text.chars().count() > crate::smart_routing::MAX_CUSTOM_RULES_CHARS {
                    return RoutingOutcome::Failed(fail_with_code(
                        format!(
                            "routing.customRules must be at most {} characters",
                            crate::smart_routing::MAX_CUSTOM_RULES_CHARS
                        ),
                        "invalid_provider_routing",
                    ));
                }
                if text.is_empty() {
                    None
                } else {
                    Some(text.to_string())
                }
            }
            Some(_) => {
                return RoutingOutcome::Failed(fail_with_code(
                    "routing.customRules must be a string".to_string(),
                    "invalid_provider_routing",
                ));
            }
        };
        let mut excluded_providers: Vec<String> = Vec::new();
        if let Some(raw_excluded) = get(input, "excludedProviders") {
            if !raw_excluded.is_null() {
                let Some(items) = raw_excluded.as_array() else {
                    return RoutingOutcome::Failed(fail_with_code(
                        "routing.excludedProviders must be an array".to_string(),
                        "invalid_provider_routing",
                    ));
                };
                let mut seen = HashSet::new();
                // 排除清单不设条数上限（2026-12-08 去掉 MAX_EXCLUDED_PROVIDERS=64）；
                // 单项的 trim/去重/长度过滤保留。
                for item in items.iter() {
                    if let Some(text) = item
                        .as_str()
                        .map(js_trim)
                        .filter(|s| !s.is_empty() && s.len() <= 180)
                    {
                        let owned = text.to_string();
                        if seen.insert(owned.clone()) {
                            excluded_providers.push(owned);
                        }
                    }
                }
            }
        }
        let mut value = Map::new();
        value.insert("version".to_string(), json!(1));
        value.insert("provider".to_string(), Value::String("smart".to_string()));
        value.insert(
            "tiering".to_string(),
            Value::String("intelligence".to_string()),
        );
        value.insert("evaluator".to_string(), Value::String(evaluator.clone()));
        value.insert("auxTimeoutMs".to_string(), json!(aux_timeout_ms as i64));
        value.insert("preference".to_string(), Value::String(preference));
        value.insert(
            "allowAutoEffort".to_string(),
            Value::Bool(allow_auto_effort),
        );
        value.insert(
            "reevalIntervalMs".to_string(),
            json!(reeval_interval_ms as i64),
        );
        value.insert("onUnknown".to_string(), Value::String(on_unknown));
        if let Some(rules) = custom_rules {
            value.insert("customRules".to_string(), Value::String(rules));
        }
        if let Some(pm) = pool_mode {
            value.insert("poolMode".to_string(), Value::String(pm));
        }
        if !excluded_providers.is_empty() {
            value.insert(
                "excludedProviders".to_string(),
                Value::Array(excluded_providers.into_iter().map(Value::String).collect()),
            );
        }
        // 若用户额外配置了外部 Jev 网关作为语义增强，做合法校验并透传；默认走 Aux（失败本地规则兜底）。
        if has_explicit_gateway || evaluator == "jev" {
            let target = match validate_routing_target_value(facts, Some(input)) {
                Ok(v) => v,
                Err(error) => return RoutingOutcome::Failed(error),
            };
            if let Some(gw) = get(&target, "gateway") {
                value.insert("gateway".to_string(), gw.clone());
            }
            if let Some(ep) = get(&target, "endpoint") {
                value.insert("endpoint".to_string(), ep.clone());
            }
            if let Some(model) = get(&target, "model") {
                value.insert("model".to_string(), model.clone());
            }
            if let Some(key_name) = get(&target, "apiKeyName") {
                value.insert("apiKeyName".to_string(), key_name.clone());
            }
        }
        value.insert("tiers".to_string(), Value::Array(Vec::new()));
        value.insert("escalation".to_string(), Value::Object(Map::new()));
        return RoutingOutcome::Value(Value::Object(value));
    }
    let target = match validate_routing_target_value(facts, Some(input)) {
        Ok(value) => value,
        Err(error) => return RoutingOutcome::Failed(error),
    };
    let gateway = js_string(get(&target, "gateway").unwrap_or(&Value::Null));
    // Absent for a preset (destructured as `undefined`, i.e. omitted below).
    let endpoint = match get(&target, "endpoint") {
        Some(value) => js_string(value),
        None => String::new(),
    };
    let model = js_string(get(&target, "model").unwrap_or(&Value::Null));
    let api_key_name = js_string(get(&target, "apiKeyName").unwrap_or(&Value::Null));
    let timeout_ms = match get(input, "timeoutMs") {
        None => DEFAULT_ROUTING_TIMEOUT_MS as f64,
        Some(value) if value.is_null() => DEFAULT_ROUTING_TIMEOUT_MS as f64,
        Some(value) => js_number(value),
    };
    if !is_safe_integer(timeout_ms)
        || timeout_ms < MIN_ROUTING_TIMEOUT_MS as f64
        || timeout_ms > MAX_ROUTING_TIMEOUT_MS as f64
    {
        return RoutingOutcome::Failed(fail_with_code(
            format!("routing.timeoutMs must be {MIN_ROUTING_TIMEOUT_MS}-{MAX_ROUTING_TIMEOUT_MS}"),
            "invalid_provider_routing",
        ));
    }
    // `String(input.onUnknown).trim().toLowerCase()` once the field exists; an
    // empty string is *not* the default here.
    let on_unknown = match get(input, "onUnknown") {
        None => "strong".to_string(),
        Some(value) if value.is_null() => "strong".to_string(),
        Some(value) => js_trim(&js_string(value)).to_lowercase(),
    };
    if !ROUTING_ON_UNKNOWN.contains(&on_unknown.as_str()) {
        return RoutingOutcome::Failed(fail_with_code(
            "routing.onUnknown must be strong, weak or priority".to_string(),
            "invalid_provider_routing",
        ));
    }
    let mut order: Vec<String> = Vec::new();
    if tiering == "price" {
        let hand_tagged = candidates
            .iter()
            .any(|candidate| get(candidate, "tier").is_some_and(truthy));
        let has_declared = array_length(get(input, "tiers")) > 0;
        if hand_tagged || has_declared {
            return RoutingOutcome::Failed(fail_with_code(
                "manual tiers are not used with price tiering".to_string(),
                "provider_routing_tier_mismatch",
            ));
        }
    } else {
        match tier_order_for(candidates, get(input, "tiers")) {
            Ok(ladder) => {
                if ladder.len() < 2 {
                    return RoutingOutcome::Failed(fail_with_code(
                        "routing requires at least two enabled candidate tiers".to_string(),
                        "provider_routing_requires_tiers",
                    ));
                }
                order = ladder;
            }
            Err(error) => return RoutingOutcome::Failed(error),
        }
    }
    let escalation_input = match get(input, "escalation") {
        Some(value) if truthy(value) && is_js_object(value) => value.clone(),
        _ => Value::Object(Map::new()),
    };
    let mut escalation = Map::new();
    if let Some(object) = escalation_input.as_object() {
        for (label, raw) in object {
            if !ROUTING_ESCALATION_KEYS.contains(&label.as_str()) {
                return RoutingOutcome::Failed(fail_with_code(
                    format!("routing.escalation.{label} is not a supported signal"),
                    "invalid_provider_routing",
                ));
            }
            if raw.is_null() {
                continue;
            }
            let number = js_number(raw);
            if !number.is_finite() || !(0.0..=1.0).contains(&number) {
                return RoutingOutcome::Failed(fail_with_code(
                    format!("routing.{label} must be between 0 and 1"),
                    "invalid_provider_routing",
                ));
            }
            escalation.insert(label.clone(), json!(number));
        }
    }
    let mut value = Map::new();
    value.insert("version".to_string(), json!(1));
    value.insert("provider".to_string(), Value::String(provider));
    value.insert("gateway".to_string(), Value::String(gateway.clone()));
    if !endpoint.is_empty() {
        // Absent for a preset: its endpoint is the table's, and persisting a
        // copy would let a stale one survive a table update.
        value.insert("endpoint".to_string(), Value::String(endpoint));
    }
    value.insert("model".to_string(), Value::String(model));
    value.insert("apiKeyName".to_string(), Value::String(api_key_name));
    value.insert("timeoutMs".to_string(), json!(timeout_ms as i64));
    value.insert("onUnknown".to_string(), Value::String(on_unknown));
    if tiering == "price" {
        // Only a price-tiered pool carries the key, so a manual pool's DTO stays
        // byte-identical to the one it had before tiering existed.
        value.insert("tiering".to_string(), Value::String(tiering));
    }
    value.insert(
        "tiers".to_string(),
        Value::Array(order.into_iter().map(Value::String).collect()),
    );
    value.insert("escalation".to_string(), Value::Object(escalation));
    RoutingOutcome::Value(Value::Object(value))
}

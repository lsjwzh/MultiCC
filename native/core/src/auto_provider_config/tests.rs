use super::*;

fn sample_facts() -> Value {
    json!({
        "gateways": [
            {
                "name": "vercel",
                "endpoint": "https://ai-gateway.vercel.sh/v1/evaluate",
                "model": "typesafe-ai/jev",
                "apiKeyName": "VERCEL_API_KEY"
            },
            {
                "name": "openrouter",
                "endpoint": "https://openrouter.ai/api/alpha/decisions",
                "model": "~typesafe/jev-latest",
                "apiKeyName": "OPENROUTER_API_KEY"
            },
            {
                "name": "typesafe",
                "endpoint": "https://api.typesafe.ai/v1/systemone",
                "model": "jev-latest",
                "apiKeyName": "TYPESAFE_API_KEY"
            }
        ],
        "defaultGateway": "vercel",
        "customGateway": "custom",
        "customApiKeyName": "JEV_CUSTOM_API_KEY",
        "customModel": "jev-latest",
        "maxEndpointChars": 300,
        "nativeOpenCodePrefix": "opencode-native:",
        "nativeOpenCodeIdPattern": "^[a-z0-9][a-z0-9._-]{0,63}$",
        "nativeOpenCodeIdIgnoreCase": true,
        "nativeVendorSuffix": "-native:",
        "vendorNativeClis": ["qoder", "codebuddy", "agy", "pi", "commandcode", "dsh", "grok"],
        "nativeVendorIdPattern": "^[a-z0-9][a-z0-9._-]{0,63}$",
        "nativeVendorIdIgnoreCase": true,
        "nativeVendorModelPattern": "^[A-Za-z0-9][A-Za-z0-9._:\\/-]{0,118}[A-Za-z0-9._/-]$",
        "nativeVendorModelIgnoreCase": false
    })
}

#[test]
fn keeps_preset_provenance_and_ignores_unusable_values() {
    let facts = sample_facts();
    let base = json!({
        "version": 1,
        "mode": "auto",
        "protocol": "anthropic",
        "presetId": "  p1abc  ",
        "candidates": [
            { "providerId": "codebuddy-native:codebuddy", "cli": "codebuddy", "model": "deepseek-v4.1-flash" },
            { "providerId": "qoder-native:qoder", "cli": "qoder", "model": "auto" },
        ],
    });
    let request = json!({ "facts": facts.clone(), "input": base });
    let out: Value =
        serde_json::from_str(&normalize_stored_provider_selection(&request.to_string()).unwrap())
            .unwrap();
    assert_eq!(out["presetId"], json!("p1abc"));

    // Anything but a short string is simply not echoed back; the pool stays valid.
    for garbage in [json!(7), json!("   "), json!("x".repeat(MAX_PRESET_ID + 1))] {
        let mut input = base.clone();
        input["presetId"] = garbage;
        let request = json!({ "facts": facts.clone(), "input": input });
        let out: Value = serde_json::from_str(
            &normalize_stored_provider_selection(&request.to_string()).unwrap(),
        )
        .unwrap();
        assert!(out.get("presetId").is_none(), "unexpected presetId: {out}");
        assert_eq!(out["candidates"].as_array().unwrap().len(), 2);
    }
}

#[test]
fn attempt_budget_is_the_enabled_pool_not_a_legacy_max_attempts() {
    let facts = sample_facts();
    let pool = |max_attempts: Value| {
        let mut input = json!({
            "version": 1,
            "mode": "auto",
            "protocol": "anthropic",
            "candidates": [
                { "providerId": "codebuddy-native:codebuddy", "cli": "codebuddy", "model": "auto" },
                { "providerId": "qoder-native:qoder", "cli": "qoder", "model": "auto" },
                { "providerId": "agy-native:agy", "cli": "agy", "model": "auto" },
                { "providerId": "pi-native:pi", "cli": "pi", "model": "auto" },
                { "providerId": "dsh-native:dsh", "cli": "dsh", "model": "auto" },
            ],
        });
        if !max_attempts.is_null() {
            input["maxAttempts"] = max_attempts;
        }
        let request = json!({ "facts": facts.clone(), "input": input });
        serde_json::from_str::<Value>(
            &normalize_stored_provider_selection(&request.to_string()).unwrap(),
        )
        .unwrap()
    };
    // Every accepted legacy value (2..4) and an absent one normalize to the
    // enabled candidate count; the stored value never caps the switch loop.
    for legacy in [json!(2), json!(3), json!(4), Value::Null] {
        assert_eq!(pool(legacy.clone())["maxAttempts"], json!(5), "{legacy:?}");
    }
    // A value equal to the pool is accepted too (today's web clients derive
    // it themselves), but anything above the pool is still malformed.
    assert_eq!(pool(json!(5))["maxAttempts"], json!(5));
    assert_eq!(pool(json!(6)), Value::Null);
    // A disabled candidate does not buy an attempt.
    let mut input = json!({
        "version": 1,
        "mode": "auto",
        "protocol": "anthropic",
        "maxAttempts": 2,
        "candidates": [
            { "providerId": "codebuddy-native:codebuddy", "cli": "codebuddy", "model": "auto" },
            { "providerId": "qoder-native:qoder", "cli": "qoder", "model": "auto" },
            { "providerId": "agy-native:agy", "cli": "agy", "model": "auto", "enabled": false },
        ],
    });
    let request = json!({ "facts": facts, "input": input });
    let out: Value =
        serde_json::from_str(&normalize_stored_provider_selection(&request.to_string()).unwrap())
            .unwrap();
    assert_eq!(out["maxAttempts"], json!(2));
    // A stored legacy 3 or 4 keeps validating even with only two enabled
    // lines (old clients defaulted to 3); the output is still the count.
    for legacy in [json!(3), json!(4)] {
        input["maxAttempts"] = legacy.clone();
        let request = json!({ "facts": facts.clone(), "input": input.clone() });
        let out: Value = serde_json::from_str(
            &normalize_stored_provider_selection(&request.to_string()).unwrap(),
        )
        .unwrap();
        assert_eq!(out["maxAttempts"], json!(2), "{legacy:?}");
    }
    input["maxAttempts"] = json!(5);
    let request = json!({ "facts": facts, "input": input });
    let out: Value =
        serde_json::from_str(&normalize_stored_provider_selection(&request.to_string()).unwrap())
            .unwrap();
    assert_eq!(
        out,
        Value::Null,
        "nothing above the legacy ceiling is valid"
    );
}

#[test]
fn snapshot_matches_the_exported_contract() {
    let snapshot: Value =
        serde_json::from_str(&facts(&sample_facts().to_string()).unwrap()).unwrap();
    assert_eq!(
        snapshot["protocols"],
        json!(["anthropic", "openai_responses"])
    );
    assert_eq!(
        snapshot["routingGateways"],
        json!(["vercel", "openrouter", "typesafe", "custom"])
    );
    assert_eq!(snapshot["defaultRoutingApiKey"], json!("VERCEL_API_KEY"));
    assert_eq!(snapshot["maxRoutingEndpointChars"], json!(300));
    assert_eq!(snapshot["maxTiers"], json!(6));
}

#[test]
fn lone_surrogate_requests_reach_validation_not_a_parse_error() {
    // JSON.stringify on the JS side emits "\ud834" for a sliced surrogate;
    // the old JS implementation passed that text through to the rules, so
    // parsing must be lenient and surface U+FFFD, not reject the request.
    let facts = serde_json::to_string(&sample_facts()).unwrap();
    let request = format!(r#"{{"facts":{facts},"endpoint":"x\ud834"}}"#);
    assert_eq!(
        custom_endpoint_error(&request).unwrap(),
        serde_json::to_string("routing.endpoint must be a URL").unwrap()
    );
    let request = r#"{"selection":{"candidates":[{"cli":"\ud834"}]}}"#;
    assert_eq!(
        selection_clis(request).unwrap(),
        serde_json::to_string(&json!(["\u{fffd}"])).unwrap()
    );
}

#[test]
fn javascript_string_number_and_trim_semantics() {
    assert_eq!(js_string(&json!([1, null, "a"])), "1,,a");
    assert_eq!(js_string(&json!({"a": 1})), "[object Object]");
    assert_eq!(js_string(&json!(-0.0)), "0");
    assert_eq!(js_number(&json!("0x10")), 16.0);
    assert!(js_number(&json!("0x10x")).is_nan());
    assert!(js_number(&json!("inf")).is_nan());
    assert_eq!(js_number(&json!(["7"])), 7.0);
    assert!(js_number(&json!([1, 2])).is_nan());
    assert_eq!(js_trim("\u{feff} a \u{3000}"), "a");
    assert_eq!(utf16_len("😀"), 2);
    assert!(!truthy(&json!(0)));
    assert!(truthy(&json!([0])));
    assert!(!truthy(&json!({"__jsnum__": "NaN"})));
}

#[test]
fn endpoint_rules_use_whatwg_urls() {
    let facts = Facts::from_value(&sample_facts()).unwrap();
    let check =
        |endpoint: &str| custom_endpoint_error_value(&facts, &Value::String(endpoint.to_string()));
    assert_eq!(check("https://jev.example/v1"), None);
    assert_eq!(check("http://127.0.0.1:8080/e"), None);
    assert_eq!(check("http://localhost/e"), None);
    assert_eq!(check("http://[::1]/e"), None);
    assert_eq!(
        check("http://jev.example/e").as_deref(),
        Some("routing.endpoint must use https (http only for a loopback host)")
    );
    assert_eq!(
        check("jev.example/v1").as_deref(),
        Some("routing.endpoint must be a URL")
    );
    assert_eq!(
        check("").as_deref(),
        Some("routing.endpoint is required for the custom gateway")
    );
    let long = format!("https://x.example/{}", "y".repeat(400));
    assert!(check(&long).unwrap().contains("at most 300"));
}

#[test]
fn recorded_vectors_match() {
    // Recorded from the JavaScript implementation this module replaced
    // (its tests plus hand-made edge cases), so the port stays byte-equal.
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/auto_provider_config_vectors.json"
    );
    let text = std::fs::read_to_string(path).unwrap_or_else(|error| panic!("read {path}: {error}"));
    let document: Value = serde_json::from_str(&text).unwrap();
    let facts = document["facts"].clone();
    let vectors = document["vectors"].as_array().unwrap();
    let mut passed = 0usize;
    let mut skipped = 0usize;
    for vector in vectors {
        let kind = vector["kind"].as_str().unwrap();
        if vector.get("threw").is_some_and(|value| !value.is_null()) {
            skipped += 1;
            continue;
        }
        match kind {
            "validateProviderSelection" => run_validation_vector(&facts, vector),
            "protocolOf" => {
                let request = json!({"facts": facts, "provider": vector["input"].clone()});
                let actual = protocol_of(&request.to_string()).unwrap();
                assert_same_json(&actual, &vector["expected"], kind);
            }
            "trustDomainOf" => {
                let request = json!({"facts": facts, "provider": vector["input"].clone()});
                let actual = trust_domain_of(&request.to_string()).unwrap();
                assert_same_json(&actual, &vector["expected"], kind);
            }
            "customEndpointError" => {
                let request = json!({"facts": facts, "endpoint": vector["input"].clone()});
                let actual = custom_endpoint_error(&request.to_string()).unwrap();
                assert_same_json(&actual, &vector["expected"], kind);
            }
            "validateRoutingTarget" => {
                let request = json!({"facts": facts, "input": vector["input"].clone()});
                let actual = validate_routing_target(&request.to_string()).unwrap();
                assert_same_json(&actual, &vector["expected"], kind);
            }
            "jevTarget" => {
                let request = json!({"facts": facts, "routing": vector["input"].clone()});
                let actual = jev_target(&request.to_string()).unwrap();
                assert_same_json(&actual, &vector["expected"], kind);
            }
            "normalizeStoredProviderSelection" => {
                let request = json!({"facts": facts, "input": vector["input"].clone()});
                let actual = normalize_stored_provider_selection(&request.to_string()).unwrap();
                assert_same_json(&actual, &vector["expected"], kind);
            }
            "providerSelectionDto" => {
                let request = json!({"facts": facts, "input": vector["input"].clone()});
                let actual = provider_selection_dto(&request.to_string()).unwrap();
                assert_same_json(&actual, &vector["expected"], kind);
            }
            "primaryProviderCandidate" => {
                let request = json!({
                    "facts": facts,
                    "selection": vector["input"].clone(),
                    "cli": vector.get("cli").cloned().unwrap_or(Value::Null),
                });
                let actual = primary_provider_candidate(&request.to_string()).unwrap();
                let expected = vector["expected"].clone();
                let expected_index = match expected {
                    Value::Null => Value::Null,
                    other => {
                        let selection = vector["input"].clone();
                        let candidates = get(&selection, "candidates")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default();
                        let position = candidates
                            .iter()
                            .position(|item| json_equal(item, &other))
                            .expect("recorded candidate present");
                        json!(position)
                    }
                };
                assert_same_json(&actual, &json!({ "index": expected_index }), kind);
            }
            "selectionClis" => {
                let request = json!({"facts": facts, "selection": vector["input"].clone()});
                let actual = selection_clis(&request.to_string()).unwrap();
                assert_same_json(&actual, &vector["expected"], kind);
            }
            "catalogFor" => run_catalog_vector(&facts, vector),
            other => panic!("unknown vector kind {other}"),
        }
        passed += 1;
    }
    assert!(passed > 0, "no vectors");
    eprintln!("vectors passed={passed} skipped={skipped}");
}

fn run_validation_vector(facts: &Value, vector: &Value) {
    // Legacy recorded vectors that expected the removed `provider_trust_mismatch`
    // error now pass validation with `allowCrossTrust` normalized to `true`.
    let legacy_trust_mismatch =
        vector["expected"]["code"].as_str() == Some("provider_trust_mismatch");
    let calls = vector["calls"].as_array().cloned().unwrap_or_default();
    let mut cursor = 0usize;
    let mut answers: Vec<Value> = Vec::new();
    loop {
        let request = json!({
            "facts": facts,
            "input": vector.get("input").cloned().unwrap_or(Value::Null),
            "options": vector.get("options").cloned().unwrap_or_else(|| json!({})),
            "providers": vector.get("providers").cloned().unwrap_or(Value::Null),
            "answers": answers,
        });
        let reply: Value =
            serde_json::from_str(&validate_provider_selection(&request.to_string()).unwrap())
                .unwrap();
        if let Some(probe) = reply.get("probe") {
            let index = probe["index"].as_u64().unwrap() as usize;
            assert_eq!(index, answers.len(), "probe index must be sequential");
            let answer = vector_answer(facts, probe, &calls, &mut cursor);
            answers.push(answer);
            continue;
        }
        if legacy_trust_mismatch {
            assert_eq!(
                reply["result"]["ok"],
                json!(true),
                "mixed-trust pools are always allowed"
            );
            assert_eq!(
                reply["result"]["value"]["allowCrossTrust"],
                json!(true),
                "mixed-trust pools normalize allowCrossTrust to true"
            );
            break;
        }
        assert_same_json(
            &serde_json::to_string(&reply["result"]).unwrap(),
            &vector["expected"],
            "validateProviderSelection",
        );
        break;
    }
    assert_eq!(
        cursor,
        calls.len(),
        "every recorded callback must be replayed"
    );
}

fn vector_answer(facts: &Value, probe: &Value, calls: &[Value], cursor: &mut usize) -> Value {
    let _ = facts;
    match probe["kind"].as_str().unwrap() {
        "catalog" => {
            let lane = probe["cli"].as_str().unwrap_or_default().to_string();
            let start = *cursor;
            assert_eq!(
                calls[start]["kind"].as_str(),
                Some("appTypeForCli"),
                "catalog probe must follow an appTypeForCli call"
            );
            assert_eq!(calls[start]["cli"].as_str(), Some(lane.as_str()));
            let app_type = calls[start].get("result").cloned().unwrap_or(Value::Null);
            *cursor += 1;
            let mut has_app_types = false;
            let mut app_types = Value::Null;
            if calls.get(*cursor).and_then(|call| call["kind"].as_str()) == Some("appTypesForCli") {
                has_app_types = true;
                app_types = calls[*cursor].get("result").cloned().unwrap_or(Value::Null);
                *cursor += 1;
            }
            let mut list_calls: Vec<Value> = Vec::new();
            while calls.get(*cursor).and_then(|call| call["kind"].as_str()) == Some("listProviders")
            {
                list_calls.push(calls[*cursor]["result"].clone());
                *cursor += 1;
            }
            let plan_request = json!({
                "cli": lane,
                "appType": app_type,
                "appTypes": app_types,
                "hasAppTypesForCli": has_app_types,
            });
            let plan: Value =
                serde_json::from_str(&catalog_app_types(&plan_request.to_string()).unwrap())
                    .unwrap();
            let app_types_used = plan["list"].as_array().is_some_and(|list| !list.is_empty());
            let flat: Vec<Value> = if app_types_used {
                let mut flat = Vec::new();
                for result in list_calls {
                    match result {
                        Value::Array(items) => flat.extend(items),
                        other => flat.push(other),
                    }
                }
                flat
            } else {
                list_calls
                    .into_iter()
                    .next()
                    .and_then(|result| result.as_array().cloned())
                    .unwrap_or_default()
            };
            let providers: Vec<Value> = flat.iter().map(project_provider).collect();
            json!({
                "catalog": {
                    "appType": app_type,
                    "cli": lane,
                    "providers": providers,
                }
            })
        }
        "supportsCli" => {
            assert_eq!(
                calls[*cursor]["kind"].as_str(),
                Some("providerSupportsCli"),
                "supports probe must follow a providerSupportsCli call"
            );
            assert_eq!(calls[*cursor]["cli"], probe["cli"]);
            let value = calls[*cursor].get("result").cloned().unwrap_or(Value::Null);
            *cursor += 1;
            json!({ "value": value })
        }
        "modelValid" => {
            assert_eq!(
                calls[*cursor]["kind"].as_str(),
                Some("modelValidForProvider"),
                "model probe must follow a modelValidForProvider call"
            );
            assert_eq!(calls[*cursor]["providerId"], probe["providerId"]);
            assert_eq!(calls[*cursor]["model"], probe["model"]);
            let value = calls[*cursor].get("result").cloned().unwrap_or(Value::Null);
            *cursor += 1;
            json!({ "value": value })
        }
        other => panic!("unknown probe kind {other}"),
    }
}

fn project_provider(item: &Value) -> Value {
    let mut object = Map::new();
    for key in [
        "id",
        "protocol",
        "apiFormat",
        "isOfficial",
        "appType",
        "compatibleClis",
    ] {
        if let Some(value) = item.as_object().and_then(|object| object.get(key)) {
            object.insert(key.to_string(), value.clone());
        }
    }
    Value::Object(object)
}

fn run_catalog_vector(facts: &Value, vector: &Value) {
    let _ = facts;
    let expected = &vector["expected"];
    if expected.is_null() {
        return;
    }
    let calls = vector["calls"].as_array().cloned().unwrap_or_default();
    let cli = vector["cli"].clone();
    let app_type = vector.get("appType").cloned().unwrap_or(Value::Null);
    let app_types = vector.get("appTypes").cloned().unwrap_or(Value::Null);
    let has_app_types = vector.get("hasAppTypesForCli").is_some_and(truthy);
    let plan_request = json!({
        "cli": cli,
        "appType": app_type,
        "appTypes": app_types,
        "hasAppTypesForCli": has_app_types,
    });
    let plan: Value =
        serde_json::from_str(&catalog_app_types(&plan_request.to_string()).unwrap()).unwrap();
    let app_types_used = plan["list"].as_array().is_some_and(|list| !list.is_empty());
    let list_results: Vec<Value> = calls
        .iter()
        .filter(|call| call["kind"].as_str() == Some("listProviders"))
        .map(|call| call["result"].clone())
        .collect();
    let flat: Vec<Value> = if app_types_used {
        let mut flat = Vec::new();
        for result in list_results {
            match result {
                Value::Array(items) => flat.extend(items),
                other => flat.push(other),
            }
        }
        flat
    } else {
        list_results
            .into_iter()
            .next()
            .and_then(|result| result.as_array().cloned())
            .unwrap_or_default()
    };
    let mut keys: Vec<String> = Vec::new();
    for item in &flat {
        let key = js_member_string(item, "id");
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    assert_eq!(json!(keys), expected["byIdKeys"], "catalogFor keys");
}

fn assert_same_json(actual: &str, expected: &Value, label: &str) {
    let actual: Value =
        serde_json::from_str(actual).unwrap_or_else(|error| panic!("{label}: {error}"));
    let expected: Value = expected.clone();
    assert!(
        json_equal(&actual, &expected),
        "{label}: value mismatch\nactual={actual}\nexpected={expected}"
    );
    assert!(
        keys_match(&actual, &expected),
        "{label}: key order mismatch\nactual={actual}\nexpected={expected}"
    );
}

fn keys_match(actual: &Value, expected: &Value) -> bool {
    match (actual, expected) {
        (Value::Object(a), Value::Object(b)) => {
            let a_keys: Vec<&String> = a.keys().collect();
            let b_keys: Vec<&String> = b.keys().collect();
            a_keys == b_keys
                && a.iter()
                    .all(|(key, value)| b.get(key).is_some_and(|other| keys_match(value, other)))
        }
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len()
                && a.iter()
                    .zip(b.iter())
                    .all(|(left, right)| keys_match(left, right))
        }
        _ => true,
    }
}

#[test]
fn smart_routing_preserves_exclusion_mode_and_supports_more_than_12_candidates() {
    let facts = sample_facts();
    let candidates: Vec<Value> = (1..=15)
        .map(|i| {
            json!({
                "providerId": format!("line-{i}"),
                "cli": "claude",
                "autoModel": true,
                "effort": "auto",
                "priority": i,
            })
        })
        .collect();
    let smart_input = json!({
        "version": 1,
        "mode": "auto",
        "protocol": "anthropic",
        "candidates": candidates,
        "routing": {
            "version": 1,
            "provider": "smart",
            "tiering": "intelligence",
            "evaluator": "aux",
            "poolMode": "exclude",
            "excludedProviders": ["claude:ignored-1", "codex-exp:ignored-2", "claude:ignored-1"],
        }
    });
    let req = json!({ "facts": facts.clone(), "input": smart_input.clone() });
    let out: Value =
        serde_json::from_str(&normalize_stored_provider_selection(&req.to_string()).unwrap())
            .unwrap();
    assert_eq!(out["candidates"].as_array().unwrap().len(), 15);
    assert_eq!(out["routing"]["poolMode"], "exclude");
    assert_eq!(
        out["routing"]["excludedProviders"],
        json!(["claude:ignored-1", "codex-exp:ignored-2"])
    );

    // 排除清单不设条数上限（2026-12-08 起）：70 条全保留、去重照旧。
    let excluded: Vec<Value> = (1..=70)
        .map(|i| json!(format!("claude:excluded-{i}")))
        .collect();
    let mut wide = smart_input.clone();
    wide["routing"]["excludedProviders"] = Value::Array(excluded);
    let req = json!({ "facts": facts.clone(), "input": wide });
    let out: Value =
        serde_json::from_str(&normalize_stored_provider_selection(&req.to_string()).unwrap())
            .unwrap();
    assert_eq!(
        out["routing"]["excludedProviders"]
            .as_array()
            .unwrap()
            .len(),
        70
    );

    // 非智能模式仍维持 12 条上限，保持旧契约兼容
    let order_input = json!({
        "version": 1,
        "mode": "auto",
        "protocol": "anthropic",
        "candidates": (1..=13).map(|i| json!({ "providerId": format!("line-{i}"), "cli": "claude" })).collect::<Vec<_>>(),
    });
    let order_req = json!({ "facts": facts, "input": order_input });
    let order_out: Value =
        serde_json::from_str(&normalize_stored_provider_selection(&order_req.to_string()).unwrap())
            .unwrap();
    assert!(order_out.is_null());
}

#[test]
fn normalize_detail_keeps_the_rejection_reason() {
    let facts = sample_facts();
    // 非智能池超 12 条上限——调用方要能看到具体原因，而不是一句光秃秃的
    // "invalid provider selection"。
    let oversized = json!({
        "version": 1,
        "mode": "auto",
        "candidates": (1..=13).map(|i| json!({
            "providerId": format!("line-{i}"), "cli": "claude",
        })).collect::<Vec<_>>(),
    });
    let req = json!({ "facts": facts.clone(), "input": oversized });
    let detail: Value = serde_json::from_str(
        &normalize_stored_provider_selection_detail(&req.to_string()).unwrap(),
    )
    .unwrap();
    assert!(detail["selection"].is_null());
    assert_eq!(
        detail["error"],
        json!(format!(
            "Auto Provider requires 2-{MAX_CANDIDATES} candidates"
        ))
    );
    assert_eq!(detail["code"], json!("invalid_provider_candidates"));

    // 智能池不设上限（2026-12-08 起）：57 条全量线路池合法。
    let smart_full = json!({
        "version": 1,
        "mode": "auto",
        "candidates": (1..=57).map(|i| json!({
            "providerId": format!("line-{i}"), "cli": "claude",
            "autoModel": true, "effort": "auto",
        })).collect::<Vec<_>>(),
        "routing": { "version": 1, "provider": "smart", "tiering": "intelligence" },
    });
    let req = json!({ "facts": facts.clone(), "input": smart_full });
    let detail: Value = serde_json::from_str(
        &normalize_stored_provider_selection_detail(&req.to_string()).unwrap(),
    )
    .unwrap();
    assert_eq!(
        detail["selection"]["candidates"].as_array().unwrap().len(),
        57
    );
    assert!(detail["error"].is_null() && detail["code"].is_null());

    // 超过 priority 上限（100）也不拒：按池内顺序截断取前 100，调用方拿着
    // 截断前条数填的 maxAttempts（120）一并容忍，归一化值恒等于池子大小。
    let over_priority = json!({
        "version": 1,
        "mode": "auto",
        "maxAttempts": 120,
        "candidates": (1..=120).map(|i| json!({
            "providerId": format!("line-{i}"), "cli": "claude",
            "autoModel": true, "effort": "auto",
        })).collect::<Vec<_>>(),
        "routing": { "version": 1, "provider": "smart", "tiering": "intelligence" },
    });
    let req = json!({ "facts": facts.clone(), "input": over_priority });
    let detail: Value = serde_json::from_str(
        &normalize_stored_provider_selection_detail(&req.to_string()).unwrap(),
    )
    .unwrap();
    let kept = detail["selection"]["candidates"].as_array().unwrap();
    assert_eq!(kept.len(), MAX_CANDIDATE_PRIORITY);
    assert_eq!(kept[0]["providerId"], json!("line-1"));
    assert_eq!(kept[99]["providerId"], json!("line-100"));
    assert_eq!(detail["selection"]["maxAttempts"], json!(100));
    assert!(detail["error"].is_null() && detail["code"].is_null());

    // 合法输入：selection 有值，error/code 为 null。
    let valid = json!({
        "version": 1,
        "mode": "auto",
        "protocol": "anthropic",
        "candidates": [
            { "providerId": "a", "cli": "claude", "autoModel": true, "effort": "auto" },
            { "providerId": "b", "cli": "claude", "autoModel": true, "effort": "auto" },
        ],
        "routing": { "version": 1, "provider": "smart", "tiering": "intelligence" },
    });
    let req = json!({ "facts": facts, "input": valid });
    let detail: Value = serde_json::from_str(
        &normalize_stored_provider_selection_detail(&req.to_string()).unwrap(),
    )
    .unwrap();
    assert_eq!(
        detail["selection"]["candidates"].as_array().unwrap().len(),
        2
    );
    assert!(detail["error"].is_null() && detail["code"].is_null());

    // null 输入 = 清除自动挑选：selection null 但不是错误。
    let req = json!({ "facts": sample_facts(), "input": Value::Null });
    let detail: Value = serde_json::from_str(
        &normalize_stored_provider_selection_detail(&req.to_string()).unwrap(),
    )
    .unwrap();
    assert!(detail["selection"].is_null() && detail["error"].is_null());
}

#[test]
fn regex_cache_is_capped_at_256_entries() {
    for idx in 0..320 {
        let pattern = format!(r"^cap_probe_{idx}_[a-z]+$");
        let compiled = compile_regex(&pattern, false).expect("valid pattern compiles");
        assert!(compiled.is_match(&format!("cap_probe_{idx}_ok")));
    }
    let len = regex_cache().lock().expect("regex cache lock").len();
    assert!(
        len <= MAX_REGEX_CACHE_ENTRIES,
        "expected regex cache len <= {MAX_REGEX_CACHE_ENTRIES}, got {len}"
    );
    assert_eq!(len, MAX_REGEX_CACHE_ENTRIES);
}

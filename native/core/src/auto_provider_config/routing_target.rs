use super::*;

// ── routing target ─────────────────────────────────────────────────────────

pub(super) fn routing_source(input: Option<&Value>) -> &Value {
    match input {
        Some(value) if value.is_object() => value,
        _ => &Value::Null,
    }
}

pub(super) fn validate_routing_target_value(
    facts: &Facts,
    input: Option<&Value>,
) -> Result<Value, Value> {
    let source = routing_source(input);
    let gateway_value = get(source, "gateway");
    let gateway = if is_nullish(gateway_value) || value_is_empty_string(gateway_value) {
        facts.default_gateway.clone()
    } else {
        js_trim(&js_string(gateway_value.unwrap_or(&Value::Null))).to_lowercase()
    };
    if !facts.is_routing_gateway(&gateway) {
        return Err(fail_with_code(
            format!("unsupported routing gateway {gateway}"),
            "invalid_provider_routing",
        ));
    }
    let preset = facts.gateway(&gateway).cloned();
    if preset.is_some() {
        if let Some(endpoint) = get(source, "endpoint") {
            if !endpoint.is_null() && !js_trim(&js_string(endpoint)).is_empty() {
                return Err(fail_with_code(
                    "routing.endpoint is only allowed for the custom gateway".to_string(),
                    "invalid_provider_routing",
                ));
            }
        }
    }
    let endpoint = if gateway == facts.custom_gateway {
        js_trim(&js_string_or_empty(get(source, "endpoint"))).to_string()
    } else {
        preset
            .as_ref()
            .map(|entry| entry.endpoint.clone())
            .unwrap_or_default()
    };
    if gateway == facts.custom_gateway {
        if let Some(problem) = custom_endpoint_error_value(facts, &Value::String(endpoint.clone()))
        {
            return Err(fail_with_code(problem, "invalid_provider_routing"));
        }
    }
    let api_key_default = preset
        .as_ref()
        .map(|entry| entry.api_key_name.clone())
        .unwrap_or_else(|| facts.custom_api_key_name.clone());
    let api_key_name = match get(source, "apiKeyName") {
        None => api_key_default,
        Some(value) if value.is_null() => api_key_default,
        Some(value) => {
            let text = js_trim(&js_string(value)).to_string();
            if text.is_empty() {
                api_key_default
            } else {
                text
            }
        }
    };
    if !local_regex(VAULT_NAME_PATTERN).is_match(&api_key_name) {
        return Err(fail_with_code(
            "routing.apiKeyName must be a vault entry name".to_string(),
            "invalid_provider_routing",
        ));
    }
    if gateway == facts.custom_gateway
        && !api_key_name.starts_with(CUSTOM_ROUTING_API_KEY_PREFIX)
        && !api_key_name.starts_with(LEGACY_CUSTOM_ROUTING_API_KEY_PREFIX)
    {
        return Err(fail_with_code(
            format!(
                "a custom gateway key must live in a {CUSTOM_ROUTING_API_KEY_PREFIX}* vault entry"
            ),
            "invalid_provider_routing",
        ));
    }
    let model_default = preset
        .as_ref()
        .map(|entry| entry.model.clone())
        .unwrap_or_else(|| facts.custom_model.clone());
    let model = match get(source, "model") {
        None => model_default,
        Some(value) if value.is_null() => model_default,
        Some(value) => {
            let text = js_trim(&js_string(value)).to_string();
            if text.is_empty() {
                model_default
            } else {
                text
            }
        }
    };
    if !local_regex(ROUTING_MODEL_ID_PATTERN).is_match(&model) {
        return Err(fail_with_code(
            "routing.model is invalid".to_string(),
            "invalid_provider_routing",
        ));
    }
    let mut value = Map::new();
    value.insert("gateway".to_string(), Value::String(gateway.clone()));
    if gateway == facts.custom_gateway {
        value.insert("endpoint".to_string(), Value::String(endpoint));
    }
    value.insert("model".to_string(), Value::String(model));
    value.insert("apiKeyName".to_string(), Value::String(api_key_name));
    Ok(Value::Object(value))
}

pub fn validate_routing_target(request: &str) -> Result<String, String> {
    let value: Value = crate::json_lenient::from_str(request).map_err(|error| error.to_string())?;
    let facts = require_facts(&value)?;
    let outcome = validate_routing_target_value(&facts, value.get("input"));
    let result = match outcome {
        Ok(value) => {
            let mut object = Map::new();
            object.insert("ok".to_string(), Value::Bool(true));
            object.insert("value".to_string(), value);
            Value::Object(object)
        }
        Err(error) => error,
    };
    serde_json::to_string(&result).map_err(|error| error.to_string())
}

pub(super) fn jev_target_value(facts: &Facts, routing: Option<&Value>) -> Value {
    let source = routing_source(routing);
    let named = js_trim(&js_string_or_empty(get(source, "gateway"))).to_lowercase();
    let gateway = if facts.is_routing_gateway(&named) {
        named
    } else {
        facts.default_gateway.clone()
    };
    let preset = facts.gateway(&gateway);
    let model = js_trim(&js_string_or_empty(get(source, "model"))).to_string();
    let api_key_name = js_trim(&js_string_or_empty(get(source, "apiKeyName"))).to_string();
    let endpoint = js_trim(&js_string_or_empty(get(source, "endpoint"))).to_string();
    let mut value = Map::new();
    value.insert("gateway".to_string(), Value::String(gateway.clone()));
    let endpoint_value = if gateway == facts.custom_gateway {
        if endpoint.is_empty() {
            Value::Null
        } else {
            Value::String(endpoint)
        }
    } else {
        Value::String(
            preset
                .map(|entry| entry.endpoint.clone())
                .unwrap_or_default(),
        )
    };
    value.insert("endpoint".to_string(), endpoint_value);
    let model_value = if model.is_empty() {
        preset
            .map(|entry| entry.model.clone())
            .unwrap_or_else(|| facts.custom_model.clone())
    } else {
        model
    };
    value.insert("model".to_string(), Value::String(model_value));
    let key_value = if api_key_name.is_empty() {
        preset
            .map(|entry| entry.api_key_name.clone())
            .unwrap_or_else(|| facts.custom_api_key_name.clone())
    } else {
        api_key_name
    };
    value.insert("apiKeyName".to_string(), Value::String(key_value));
    Value::Object(value)
}

pub fn jev_target(request: &str) -> Result<String, String> {
    let value: Value = crate::json_lenient::from_str(request).map_err(|error| error.to_string())?;
    let facts = require_facts(&value)?;
    let target = jev_target_value(&facts, value.get("routing"));
    serde_json::to_string(&target).map_err(|error| error.to_string())
}

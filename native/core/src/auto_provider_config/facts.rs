use super::*;

// ── cross-module facts ──────────────────────────────────────────────────────

#[derive(Clone)]
pub(super) struct Gateway {
    pub(super) name: String,
    pub(super) endpoint: String,
    pub(super) model: String,
    pub(super) api_key_name: String,
}

pub(super) struct Facts {
    pub(super) gateways: Vec<Gateway>,
    pub(super) gateway_index: HashMap<String, usize>,
    pub(super) default_gateway: String,
    pub(super) custom_gateway: String,
    pub(super) custom_api_key_name: String,
    pub(super) custom_model: String,
    pub(super) max_endpoint_chars: usize,
    pub(super) native_opencode_prefix: String,
    pub(super) native_opencode_id: Regex,
    pub(super) native_vendor_suffix: String,
    pub(super) vendor_native_clis: HashSet<String>,
    pub(super) native_vendor_id: Regex,
    pub(super) native_vendor_model: Regex,
}

pub(super) fn facts_text(object: &Value, key: &str) -> Result<String, String> {
    object
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| format!("facts.{key} must be a string"))
}

pub(super) fn facts_flag(object: &Value, key: &str) -> bool {
    object.get(key) == Some(&Value::Bool(true))
}

impl Facts {
    pub(super) fn from_value(value: &Value) -> Result<Self, String> {
        let gateways_value = value
            .get("gateways")
            .and_then(Value::as_array)
            .ok_or_else(|| "facts.gateways must be an array".to_string())?;
        let mut gateways = Vec::with_capacity(gateways_value.len());
        let mut gateway_index = HashMap::new();
        for entry in gateways_value {
            let name = facts_text(entry, "name")?;
            gateway_index.insert(name.clone(), gateways.len());
            gateways.push(Gateway {
                name,
                endpoint: facts_text(entry, "endpoint")?,
                model: facts_text(entry, "model")?,
                api_key_name: facts_text(entry, "apiKeyName")?,
            });
        }
        let vendor_native_clis = value
            .get("vendorNativeClis")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        Ok(Facts {
            gateways,
            gateway_index,
            default_gateway: facts_text(value, "defaultGateway")?,
            custom_gateway: facts_text(value, "customGateway")?,
            custom_api_key_name: facts_text(value, "customApiKeyName")?,
            custom_model: facts_text(value, "customModel")?,
            max_endpoint_chars: value
                .get("maxEndpointChars")
                .and_then(Value::as_u64)
                .ok_or_else(|| "facts.maxEndpointChars must be a number".to_string())?
                as usize,
            native_opencode_prefix: facts_text(value, "nativeOpenCodePrefix")?,
            native_opencode_id: compile_regex(
                &facts_text(value, "nativeOpenCodeIdPattern")?,
                facts_flag(value, "nativeOpenCodeIdIgnoreCase"),
            )?,
            native_vendor_suffix: facts_text(value, "nativeVendorSuffix")?,
            vendor_native_clis,
            native_vendor_id: compile_regex(
                &facts_text(value, "nativeVendorIdPattern")?,
                facts_flag(value, "nativeVendorIdIgnoreCase"),
            )?,
            native_vendor_model: compile_regex(
                &facts_text(value, "nativeVendorModelPattern")?,
                facts_flag(value, "nativeVendorModelIgnoreCase"),
            )?,
        })
    }

    pub(super) fn gateway(&self, name: &str) -> Option<&Gateway> {
        self.gateway_index
            .get(name)
            .map(|index| &self.gateways[*index])
    }

    pub(super) fn default_api_key_name(&self) -> Option<&str> {
        self.gateway(&self.default_gateway)
            .map(|gateway| gateway.api_key_name.as_str())
    }

    pub(super) fn is_routing_gateway(&self, name: &str) -> bool {
        self.gateway_index.contains_key(name) || name == self.custom_gateway
    }

    pub(super) fn routing_gateway_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .gateways
            .iter()
            .map(|gateway| gateway.name.clone())
            .collect();
        if !names.iter().any(|name| name == &self.custom_gateway) {
            names.push(self.custom_gateway.clone());
        }
        names
    }
}

pub(super) fn require_facts(request: &Value) -> Result<Facts, String> {
    let facts = request
        .get("facts")
        .ok_or_else(|| "request.facts is required".to_string())?;
    Facts::from_value(facts)
}

// ── `facts()` snapshot ──────────────────────────────────────────────────────

pub fn facts(request: &str) -> Result<String, String> {
    let value: Value = crate::json_lenient::from_str(request).map_err(|error| error.to_string())?;
    let parsed = Facts::from_value(&value)?;
    let default_api_key = parsed
        .default_api_key_name()
        .ok_or_else(|| "facts.defaultGateway names no gateway".to_string())?
        .to_string();
    let snapshot = json!({
        "protocols": PROTOCOLS,
        "autoClis": AUTO_CLIS,
        "cliSwitchPolicies": CLI_SWITCH_POLICIES,
        "routingGateways": parsed.routing_gateway_names(),
        "defaultRoutingGateway": parsed.default_gateway,
        "customRoutingGateway": parsed.custom_gateway,
        "defaultRoutingApiKey": default_api_key,
        "defaultCustomRoutingApiKey": parsed.custom_api_key_name,
        "defaultCustomRoutingModel": parsed.custom_model,
        "maxRoutingEndpointChars": parsed.max_endpoint_chars,
        "maxCandidates": MAX_CANDIDATES,
        "maxAttempts": MAX_ATTEMPTS,
        "maxTiers": MAX_TIERS,
    });
    serde_json::to_string(&snapshot).map_err(|error| error.to_string())
}

// ── protocol / trust ────────────────────────────────────────────────────────

pub(super) fn protocol_of_value(provider: &Value) -> Option<String> {
    if !truthy(provider) || tag(provider).is_some() {
        return None;
    }
    let raw = match get(provider, "protocol") {
        Some(value) if truthy(value) => Some(value.clone()),
        _ => get(provider, "apiFormat").cloned(),
    };
    let raw = raw?;
    if raw == Value::String("openai_chat".to_string()) {
        return Some("openai_responses".to_string());
    }
    match &raw {
        Value::String(text) if PROTOCOLS.contains(&text.as_str()) => Some(text.clone()),
        _ => None,
    }
}

pub(super) fn trust_domain_of_value(provider: &Value) -> &'static str {
    if truthy(provider) && truthy_opt(get(provider, "isOfficial")) {
        "official"
    } else {
        "user-managed"
    }
}

pub fn protocol_of(request: &str) -> Result<String, String> {
    let value: Value = crate::json_lenient::from_str(request).map_err(|error| error.to_string())?;
    stringify_option(protocol_of_value(
        value.get("provider").unwrap_or(&Value::Null),
    ))
}

pub fn trust_domain_of(request: &str) -> Result<String, String> {
    let value: Value = crate::json_lenient::from_str(request).map_err(|error| error.to_string())?;
    let domain = trust_domain_of_value(value.get("provider").unwrap_or(&Value::Null));
    stringify_option(Some(domain.to_string()))
}

pub(super) fn stringify_option(value: Option<String>) -> Result<String, String> {
    match value {
        Some(text) => {
            serde_json::to_string(&Value::String(text)).map_err(|error| error.to_string())
        }
        None => Ok("null".to_string()),
    }
}

// ── custom endpoint ─────────────────────────────────────────────────────────

pub(super) fn custom_endpoint_error_value(facts: &Facts, raw: &Value) -> Option<String> {
    // `String(raw == null ? '' : raw)`.
    let text = if raw.is_null() {
        String::new()
    } else {
        js_string(raw)
    };
    let endpoint = js_trim(&text).to_string();
    if endpoint.is_empty() {
        return Some("routing.endpoint is required for the custom gateway".to_string());
    }
    if utf16_len(&endpoint) > facts.max_endpoint_chars {
        return Some(format!(
            "routing.endpoint must be at most {} characters",
            facts.max_endpoint_chars
        ));
    }
    let Ok(url) = Url::parse(&endpoint) else {
        return Some("routing.endpoint must be a URL".to_string());
    };
    if !url.username().is_empty() || url.password().is_some_and(|password| !password.is_empty()) {
        return Some("routing.endpoint must not carry credentials".to_string());
    }
    if url.scheme() == "https" {
        return None;
    }
    if url.scheme() == "http"
        && url
            .host_str()
            .is_some_and(|host| LOOPBACK_HOSTS.contains(&host))
    {
        return None;
    }
    Some("routing.endpoint must use https (http only for a loopback host)".to_string())
}

pub fn custom_endpoint_error(request: &str) -> Result<String, String> {
    let value: Value = crate::json_lenient::from_str(request).map_err(|error| error.to_string())?;
    let facts = require_facts(&value)?;
    let raw = value.get("endpoint").unwrap_or(&Value::Null);
    stringify_option(custom_endpoint_error_value(&facts, raw))
}

// ── failure objects ─────────────────────────────────────────────────────────

pub(super) fn fail_with_code(error: String, code: &str) -> Value {
    let mut object = Map::new();
    object.insert("ok".to_string(), Value::Bool(false));
    object.insert("value".to_string(), Value::Null);
    object.insert("error".to_string(), Value::String(error));
    object.insert("code".to_string(), Value::String(code.to_string()));
    Value::Object(object)
}

pub(super) fn fail(error: String) -> Value {
    fail_with_code(error, "invalid_provider_selection")
}

pub(super) fn ok_null() -> Value {
    let mut object = Map::new();
    object.insert("ok".to_string(), Value::Bool(true));
    object.insert("value".to_string(), Value::Null);
    object.insert("error".to_string(), Value::Null);
    object.insert("code".to_string(), Value::Null);
    Value::Object(object)
}

use super::*;

/// Failure reasons that forbid switching the physical route inside the current
/// logical turn (the replay fence is already closed).
pub(super) const UNSAFE_HANDOFF_REASONS: [&str; 3] = [
    "unsafe_failure_phase",
    "unsafe_replay_boundary",
    "provider_replay_fence_closed",
];

/// The fields the policy chooser reads, exactly as its JavaScript bridge sends
/// them (`CANDIDATE_FIELDS` in `src/chat/auto-provider-policy.js`).
pub(super) const CANDIDATE_FIELDS: [&str; 11] = [
    "enabled",
    "providerId",
    "limitState",
    "limitReason",
    "tier",
    "cli",
    "model",
    "priority",
    "index",
    "usedPercent",
    "trustDomain",
];

/// Turns kept before the oldest is dropped. A session never has more than a
/// handful in flight (a turn plus the continuation it reserved); the cap only
/// bounds a long-lived process whose closures JavaScript has already released.
pub(super) const MAX_TURNS: usize = 128;

pub(super) fn map() -> Map<String, Value> {
    Map::new()
}

pub(super) fn put(target: &mut Map<String, Value>, key: &str, value: Value) {
    target.insert(key.to_string(), value);
}

/// `value || null`.
pub(super) fn or_null(value: Option<&Value>) -> Value {
    match value {
        Some(other) if truthy(other) => other.clone(),
        _ => Value::Null,
    }
}

pub(super) fn object(value: Map<String, Value>) -> Value {
    Value::Object(value)
}

pub(super) fn text(value: &str) -> Value {
    Value::String(value.to_string())
}

/// A JSON object from ordered pairs.
pub(super) fn record(pairs: Vec<(&str, Value)>) -> Value {
    let mut out = map();
    for (key, value) in pairs {
        put(&mut out, key, value);
    }
    object(out)
}

pub(super) fn field<'a>(value: Option<&'a Value>, key: &str) -> Option<&'a Value> {
    value
        .and_then(Value::as_object)
        .and_then(|map| map.get(key))
}

pub(super) fn field_text(value: Option<&Value>, key: &str) -> Option<String> {
    field(value, key).map(js_string)
}

/// The lane a candidate runs on (`candidate.cli || home`).
pub(super) fn lane_of(candidate: &Value, home: &str) -> String {
    match field(Some(candidate), "cli") {
        Some(value) if truthy(value) => js_string(value),
        _ => home.to_string(),
    }
}

pub(super) fn provider_id_of(candidate: &Value) -> Value {
    field(Some(candidate), "providerId")
        .cloned()
        .unwrap_or(Value::Null)
}

pub(super) fn strict_eq(left: Option<&Value>, right: Option<&Value>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => left == right,
        _ => false,
    }
}

pub(super) fn list_of(value: Option<&Value>) -> Vec<Value> {
    value.and_then(Value::as_array).cloned().unwrap_or_default()
}

pub(super) fn contains_value(list: &[Value], needle: &Value) -> bool {
    list.iter().any(|item| item == needle)
}

/// `candidate.limitState === 'exhausted'`.
pub(super) fn is_exhausted(candidate: &Value) -> bool {
    matches!(field(Some(candidate), "limitState"), Some(Value::String(state)) if state == "exhausted")
}

/// `selection.maxAttempts` (already normalized to the enabled pool size).
pub(super) fn max_attempts(selection: &Value) -> f64 {
    field(Some(selection), "maxAttempts")
        .map(js_to_number)
        .unwrap_or(f64::NAN)
}

pub(super) fn prefers_max_quota(selection: &Value) -> bool {
    field(Some(selection), "preferMaxQuota") != Some(&Value::Bool(false))
}

pub(super) fn sticky_enabled(selection: &Value) -> bool {
    truthy_opt(field(Some(selection), "sticky"))
}

pub(super) fn cli_switch(selection: &Value) -> Option<String> {
    let value = field(Some(selection), "cliSwitch")?;
    truthy(value).then(|| js_string(value))
}

pub(super) fn routing_configured(selection: &Value) -> bool {
    truthy_opt(field(Some(selection), "routing"))
}

pub(super) fn is_smart_routing(selection: &Value) -> bool {
    let Some(routing) = field(Some(selection), "routing").filter(|v| truthy(v)) else {
        return false;
    };
    let provider = field(Some(routing), "provider")
        .and_then(Value::as_str)
        .unwrap_or("");
    let tiering = field(Some(routing), "tiering")
        .and_then(Value::as_str)
        .unwrap_or("");
    provider == "smart" || tiering == "intelligence"
}

pub(super) fn smart_preference_of(selection: &Value) -> SmartPreference {
    let pref = field(Some(selection), "routing")
        .and_then(|r| field(Some(r), "preference"))
        .and_then(Value::as_str);
    SmartPreference::parse(pref)
}

pub(super) fn smart_allow_auto_effort(selection: &Value) -> bool {
    field(Some(selection), "routing").and_then(|r| field(Some(r), "allowAutoEffort"))
        != Some(&Value::Bool(false))
}

pub(super) fn smart_reeval_interval_ms(selection: &Value) -> f64 {
    field(Some(selection), "routing")
        .and_then(|r| field(Some(r), "reevalIntervalMs"))
        .map(js_to_number)
        .filter(|n| n.is_finite() && *n >= 0.0)
        .unwrap_or(crate::auto_provider_config::DEFAULT_SMART_REEVAL_INTERVAL_MS as f64)
}

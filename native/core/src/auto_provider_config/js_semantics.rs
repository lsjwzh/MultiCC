use super::*;

// ── module-owned constants ──────────────────────────────────────────────────

pub(super) const PROTOCOLS: [&str; 2] = ["anthropic", "openai_responses"];
pub(super) const PROVIDER_ID_PATTERN: &str = r"^[A-Za-z0-9._:-]{1,160}$";
pub(super) const MODEL_ID_PATTERN: &str = r"^[A-Za-z0-9._:/\[\]-]{1,100}$";
// `~` is the OpenRouter community namespace; routing.model is the only field
// that may carry it.
pub(super) const ROUTING_MODEL_ID_PATTERN: &str = r"^[A-Za-z0-9._:/\[\]~-]{1,100}$";
pub(super) const AUTO_PROVIDER_ID_PATTERN: &str = r"(?i)^auto(?::|$)";
pub(super) const MAX_CANDIDATES: usize = 12;
/// candidate.priority 的上界；同时是智能池的实际容量（超出按池内顺序截断）。
pub(super) const MAX_CANDIDATE_PRIORITY: usize = 100;
// Legacy wire ceiling. `maxAttempts` used to cap a turn's physical attempts at
// four (default three); it is now derived from the enabled candidate count, so
// the stored/wire value is accepted only for compatibility and never limits a
// turn. `facts().maxAttempts` still reports this ceiling so older clients keep
// validating their 2..4 control.
pub(super) const MAX_ATTEMPTS: usize = 4;
// Preset ids are minted by the web client (`p<base36>`), but the field is only
// a label: any short string is accepted so old/new clients can round-trip it.
pub(super) const MAX_PRESET_ID: usize = 128;
pub(super) const TIER_KEY_PATTERN: &str = r"^[A-Za-z0-9_-]{1,24}$";
pub(super) const MAX_TIERS: usize = 6;
pub(super) const ROUTING_ON_UNKNOWN: [&str; 3] = ["strong", "weak", "priority"];
pub(super) const ROUTING_ESCALATION_KEYS: [&str; 2] = ["minConfidence", "minTierProbability"];
pub(super) const CUSTOM_ROUTING_API_KEY_PREFIX: &str = "JEV_";
pub(super) const LEGACY_CUSTOM_ROUTING_API_KEY_PREFIX: &str = "jev-";
pub(super) const LOOPBACK_HOSTS: [&str; 3] = ["127.0.0.1", "localhost", "[::1]"];
pub(super) const VAULT_NAME_PATTERN: &str = r"^[A-Za-z0-9_.-]{1,64}$";
pub(super) const DEFAULT_ROUTING_TIMEOUT_MS: i64 = 2_500;
pub(super) const MIN_ROUTING_TIMEOUT_MS: i64 = 250;
pub(super) const MAX_ROUTING_TIMEOUT_MS: i64 = 10_000;
/// 智能切换默认重评间隔：24 小时（主要依据 Prompt Cache 保留周期，任务中默认锁定缓存，超期再重新智能判定）。
pub const DEFAULT_SMART_REEVAL_INTERVAL_MS: i64 = 24 * 60 * 60 * 1000;
pub(super) const MAX_SMART_REEVAL_INTERVAL_MS: i64 = 30 * 24 * 60 * 60 * 1000;
pub(super) const AUTO_CLIS: [&str; 15] = [
    "claude",
    "claude-exp",
    "codex",
    "codex-exp",
    "opencode",
    "zcode",
    "kimi",
    "dsh",
    "grok",
    "qoder",
    "codebuddy",
    "agy",
    "pi",
    "commandcode",
    "builtin",
];
pub(super) const MULTI_PROTOCOL_CLIS: [&str; 4] = ["opencode", "zcode", "grok", "builtin"];
pub(super) const CLI_SWITCH_POLICIES: [&str; 2] = ["failover", "routing"];
pub(super) const ROUTING_TIERINGS: [&str; 3] = ["manual", "price", "intelligence"];
pub(super) const ROUTING_PROVIDERS: [&str; 2] = ["jev", "smart"];
pub(super) const ROUTING_PREFERENCES: [&str; 3] = ["quality", "balanced", "quota_saver"];
pub(super) const ROUTING_EVALUATORS: [&str; 3] = ["aux", "local", "jev"];
pub(super) const ROUTING_POOL_MODES: [&str; 2] = ["exclude", "include"];
pub const DEFAULT_SMART_AUX_TIMEOUT_MS: i64 = 2_500;
pub(super) const MIN_SMART_AUX_TIMEOUT_MS: i64 = 500;
pub(super) const MAX_SMART_AUX_TIMEOUT_MS: i64 = 10_000;

// ── small JavaScript semantics ──────────────────────────────────────────────
//
// The contract is a JavaScript one: values that cross the bridge arrive as
// JSON, but the rules were written against `String(x)`, `Number(x)`,
// truthiness, `.trim()` and `.length`. These helpers reproduce those exactly
// where JSON alone would not (`undefined`, `NaN`, UTF-16 lengths, the U+FEFF
// family). `NaN`/`±Infinity`/`BigInt` are tagged by the bridge as
// `{"__jsnum__": …}` / `{"__jsbigint__": …}`.

pub(super) const TAG_NUMBER: &str = "__jsnum__";
pub(super) const TAG_BIGINT: &str = "__jsbigint__";

pub(super) fn tag(value: &Value) -> Option<(&'static str, &str)> {
    let object = value.as_object()?;
    if object.len() != 1 {
        return None;
    }
    if let Some(text) = object.get(TAG_NUMBER).and_then(Value::as_str) {
        return Some(("number", text));
    }
    if let Some(text) = object.get(TAG_BIGINT).and_then(Value::as_str) {
        return Some(("bigint", text));
    }
    None
}

/// `typeof value === 'object'` for the values JSON can carry (tags are numbers).
pub(super) fn is_js_object(value: &Value) -> bool {
    value.is_object() && tag(value).is_none()
}

pub(super) fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number
            .as_f64()
            .is_some_and(|float| float != 0.0 && !float.is_nan()),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) => true,
        Value::Object(_) => match tag(value) {
            Some(("number", text)) => !matches!(text, "NaN" | "0"),
            Some(("bigint", text)) => {
                let digits = text.strip_prefix('-').unwrap_or(text);
                !digits.is_empty() && digits != "0"
            }
            _ => true,
        },
    }
}

pub(super) fn truthy_opt(value: Option<&Value>) -> bool {
    value.is_some_and(truthy)
}

pub(super) fn format_number(number: &serde_json::Number) -> String {
    if let Some(integer) = number.as_i64() {
        return integer.to_string();
    }
    if let Some(integer) = number.as_u64() {
        return integer.to_string();
    }
    let float = number.as_f64().unwrap_or(f64::NAN);
    if float.is_nan() {
        return "NaN".to_string();
    }
    if float.is_infinite() {
        return if float.is_sign_negative() {
            "-Infinity".to_string()
        } else {
            "Infinity".to_string()
        };
    }
    if float == 0.0 {
        return "0".to_string();
    }
    let mut buffer = ryu_js::Buffer::new();
    buffer.format_finite(float).to_string()
}

/// `String(value)`. Array holes are encoded as `null` by the bridge.
pub(super) fn js_string(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => format_number(number),
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| {
                if item.is_null() {
                    String::new()
                } else {
                    js_string(item)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => match tag(value) {
            Some((_, text)) => text.to_string(),
            None => "[object Object]".to_string(),
        },
    }
}

/// `String(container.prop)`: a missing property reads as `undefined`.
pub(super) fn js_member_string(container: &Value, key: &str) -> String {
    match get(container, key) {
        Some(value) => js_string(value),
        None => "undefined".to_string(),
    }
}

/// `String(value || '')`: falsy values become the empty string.
pub(super) fn js_string_or_empty(value: Option<&Value>) -> String {
    match value {
        Some(value) if truthy(value) => js_string(value),
        _ => String::new(),
    }
}

pub(super) fn parse_number_text(text: &str) -> f64 {
    let trimmed = js_trim(text);
    if trimmed.is_empty() {
        return 0.0;
    }
    let lowered = trimmed.to_ascii_lowercase();
    match lowered.as_str() {
        "infinity" if trimmed == "Infinity" || trimmed == "+Infinity" => return f64::INFINITY,
        "-infinity" if trimmed == "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    let signed = trimmed.starts_with('+') || trimmed.starts_with('-');
    if !signed {
        // Radix literals take no sign, and `Number('0x10')` is 16.
        let radix = trimmed
            .strip_prefix("0x")
            .or_else(|| trimmed.strip_prefix("0X"))
            .map(|digits| (digits, 16))
            .or_else(|| {
                trimmed
                    .strip_prefix("0o")
                    .or_else(|| trimmed.strip_prefix("0O"))
                    .map(|digits| (digits, 8))
            })
            .or_else(|| {
                trimmed
                    .strip_prefix("0b")
                    .or_else(|| trimmed.strip_prefix("0B"))
                    .map(|digits| (digits, 2))
            });
        if let Some((digits, base)) = radix {
            return u128::from_str_radix(digits, base).map_or(f64::NAN, |integer| integer as f64);
        }
    }
    match trimmed.parse::<f64>() {
        Ok(float) => {
            if float.is_nan() {
                f64::NAN
            } else if float.is_infinite() && !lowered.contains('e') {
                // Rust also parses `inf`/`infinity`; JavaScript's `Number()`
                // only accepts the exact `Infinity` spelling (handled above).
                f64::NAN
            } else {
                float
            }
        }
        Err(_) => f64::NAN,
    }
}

/// `Number(value)`.
pub(super) fn js_number(value: &Value) -> f64 {
    match value {
        Value::Null => 0.0,
        Value::Bool(flag) => {
            if *flag {
                1.0
            } else {
                0.0
            }
        }
        Value::Number(number) => number.as_f64().unwrap_or(f64::NAN),
        Value::String(text) => parse_number_text(text),
        Value::Array(_) => parse_number_text(&js_string(value)),
        Value::Object(_) => match tag(value) {
            Some(("number", text)) => match text {
                "Infinity" => f64::INFINITY,
                "-Infinity" => f64::NEG_INFINITY,
                _ => f64::NAN,
            },
            Some(("bigint", text)) => text.parse::<f64>().unwrap_or(f64::NAN),
            _ => f64::NAN,
        },
    }
}

pub(super) fn is_safe_integer(value: f64) -> bool {
    value.is_finite() && value.fract() == 0.0 && value.abs() <= 9_007_199_254_740_991.0
}

pub(super) fn is_nullish(value: Option<&Value>) -> bool {
    value.is_none_or(Value::is_null)
}

pub(super) fn value_is(value: Option<&Value>, expected: &Value) -> bool {
    match value {
        Some(actual) => json_equal(actual, expected),
        None => false,
    }
}

pub(super) fn value_is_empty_string(value: Option<&Value>) -> bool {
    matches!(value, Some(Value::String(text)) if text.is_empty())
}

/// Structural equality; the only structural values compared here are strings
/// in practice. `NaN` is never equal.
pub(super) fn json_equal(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(a), Value::Bool(b)) => a == b,
        (Value::Number(a), Value::Number(b)) => match (a.as_f64(), b.as_f64()) {
            (Some(x), Some(y)) => x == y,
            _ => false,
        },
        (Value::String(a), Value::String(b)) => a == b,
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| json_equal(x, y))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(key, value)| b.get(key).is_some_and(|other| json_equal(value, other)))
        }
        _ => false,
    }
}

/// SameValueZero, used by `Array.prototype.includes`.
pub(super) fn same_value_zero(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(a), Value::Number(b)) => match (a.as_f64(), b.as_f64()) {
            (Some(x), Some(y)) => x == y || (x.is_nan() && y.is_nan()),
            _ => false,
        },
        _ => json_equal(left, right),
    }
}

pub(super) fn includes_value(items: &[Value], needle: &Value) -> bool {
    items.iter().any(|item| same_value_zero(item, needle))
}

pub(super) fn get<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.as_object().and_then(|object| object.get(key))
}

pub(super) fn array_length(value: Option<&Value>) -> usize {
    value.and_then(Value::as_array).map_or(0, Vec::len)
}

// ── cached regular expressions ──────────────────────────────────────────────

pub(super) const MAX_REGEX_CACHE_ENTRIES: usize = 256;

pub(super) fn regex_cache() -> &'static Mutex<HashMap<(String, bool), Regex>> {
    static CACHE: OnceLock<Mutex<HashMap<(String, bool), Regex>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(super) fn compile_regex(pattern: &str, ignore_case: bool) -> Result<Regex, String> {
    let key = (pattern.to_string(), ignore_case);
    if let Ok(cache) = regex_cache().lock() {
        if let Some(regex) = cache.get(&key) {
            return Ok(regex.clone());
        }
    }
    let source = if ignore_case {
        format!("(?i){pattern}")
    } else {
        pattern.to_string()
    };
    let regex = Regex::new(&source).map_err(|error| format!("invalid regex: {error}"))?;
    if let Ok(mut cache) = regex_cache().lock() {
        if cache.len() >= MAX_REGEX_CACHE_ENTRIES && !cache.contains_key(&key) {
            if let Some(evict_key) = cache.keys().next().cloned() {
                cache.remove(&evict_key);
            }
        }
        cache.insert(key, regex.clone());
    }
    Ok(regex)
}

pub(super) fn local_regex(pattern: &str) -> Regex {
    compile_regex(pattern, false).expect("module-owned regex compiles")
}

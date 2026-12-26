use super::*;

/// Property read; `None` is the JS value `undefined`.
pub(super) fn get(value: &JsValue, key: &str) -> Option<JsValue> {
    value.get(key).cloned()
}

pub(super) fn truthy_opt(value: &Option<JsValue>) -> bool {
    value.as_ref().is_some_and(truthy)
}

pub(super) fn pick_truthy(values: &[Option<JsValue>]) -> Option<JsValue> {
    values
        .iter()
        .find(|value| value.as_ref().is_some_and(truthy))
        .cloned()
        .flatten()
}

/// `a ?? b ?? c`: the first non-nullish operand.
pub(super) fn pick_nullish(values: &[Option<JsValue>]) -> Option<JsValue> {
    for value in values {
        match value {
            None | Some(JsValue::Null) | Some(JsValue::Undefined) => continue,
            Some(item) => return Some(item.clone()),
        }
    }
    None
}

/// `a || b || c`: the first truthy operand, or the last one (undefined when
/// the list is empty).
pub(super) fn or_value(values: &[Option<JsValue>]) -> JsValue {
    let mut last = JsValue::Undefined;
    for value in values {
        last = value.clone().unwrap_or(JsValue::Undefined);
        if truthy(&last) {
            return last;
        }
    }
    last
}

/// `String(value || '')`.
pub(super) fn string_or_empty(value: &Option<JsValue>) -> JsString {
    match value {
        Some(item) if truthy(item) => js_to_string(item),
        _ => JsString::new(),
    }
}

pub(super) fn strict_string(value: &Option<JsValue>, text: &str) -> bool {
    matches!(value, Some(JsValue::String(item)) if item == text)
}

pub(super) fn truthy_value(value: &JsValue) -> bool {
    truthy(value)
}

pub(super) fn is_object(value: &JsValue) -> bool {
    matches!(
        value,
        JsValue::Object(_) | JsValue::Array(_) | JsValue::Bytes(_) | JsValue::Date(_)
    )
}

/// `value.error && typeof value.error === 'object' ? value.error : {}`.
pub(super) fn nested_error(value: &JsValue) -> JsValue {
    match get(value, "error") {
        Some(error) if is_object(&error) => error,
        _ => JsValue::object(Vec::<(JsString, JsValue)>::new()),
    }
}

pub(super) fn is_empty_string(value: &JsValue) -> bool {
    matches!(value, JsValue::String(text) if text.is_empty())
}

pub(super) fn number_or_null(value: &Option<JsValue>) -> Option<f64> {
    let value = value.as_ref()?;
    if matches!(value, JsValue::Null | JsValue::Undefined) || is_empty_string(value) {
        return None;
    }
    let number = js_to_number(value);
    if number.is_finite() {
        Some(number)
    } else {
        None
    }
}

/// `Math.round`.
pub(super) fn js_round(value: f64) -> f64 {
    if value.is_nan() || value.is_infinite() {
        return value;
    }
    (value + 0.5).floor()
}

/// `Math.max(0, value)`: NaN wins.
pub(super) fn js_max_zero(value: f64) -> f64 {
    if value.is_nan() {
        f64::NAN
    } else if value > 0.0 {
        value
    } else {
        0.0
    }
}

pub(super) fn js_min(left: f64, right: f64) -> f64 {
    if left.is_nan() || right.is_nan() {
        f64::NAN
    } else if left < right {
        left
    } else {
        right
    }
}

pub(super) fn js_max(left: f64, right: f64) -> f64 {
    if left.is_nan() || right.is_nan() {
        f64::NAN
    } else if left > right {
        left
    } else {
        right
    }
}

pub(super) fn to_primitive(value: &JsValue) -> JsValue {
    match value {
        JsValue::Object(_) | JsValue::Array(_) | JsValue::Bytes(_) | JsValue::Date(_) => {
            JsValue::String(js_to_string(value))
        }
        other => other.clone(),
    }
}

/// `left + right` (ToPrimitive, then concatenate or add).
pub(super) fn js_add(left: &JsValue, right: &JsValue) -> JsValue {
    let left = to_primitive(left);
    let right = to_primitive(right);
    if matches!(left, JsValue::String(_)) || matches!(right, JsValue::String(_)) {
        let mut out = js_to_string(&left);
        out.push(&js_to_string(&right));
        JsValue::String(out)
    } else {
        JsValue::Number(js_to_number(&left) + js_to_number(&right))
    }
}

pub(super) fn js_object(entries: Vec<(&str, JsValue)>) -> JsValue {
    JsValue::object(entries)
}

pub(super) fn optional_number(value: Option<f64>) -> JsValue {
    value.map_or(JsValue::Null, JsValue::Number)
}

pub(super) fn optional_text(value: Option<JsString>) -> JsValue {
    value.map_or(JsValue::Null, JsValue::String)
}

pub(super) fn text_value(value: &str) -> JsValue {
    JsValue::String(JsString::from_rust_str(value))
}

pub(super) fn string_value(value: JsString) -> JsValue {
    JsValue::String(value)
}

pub(super) fn provider_or_claude(provider: &Option<JsValue>) -> JsString {
    if truthy_opt(provider) {
        js_to_string(provider.as_ref().unwrap())
    } else {
        JsString::from_rust_str("claude")
    }
}

// ---------------------------------------------------------------------------
// Facts shared with JS.
// ---------------------------------------------------------------------------

pub fn facts() -> String {
    serde_json::json!({
        "categories": CATEGORIES,
        "apiErrorSignatures": API_ERROR_SIGNATURES,
        "errorOnlyPrefixSource": ERROR_ONLY_PREFIX_SOURCE,
        "trailingErrorEnvelopeSource": TRAILING_ERROR_ENVELOPE_SOURCE,
        "trustedTextSources": TRUSTED_TEXT_SOURCES,
    })
    .to_string()
}

pub fn is_category(value: &JsValue) -> bool {
    match value {
        JsValue::String(text) => CATEGORIES.iter().any(|category| text == *category),
        _ => false,
    }
}

pub fn signatures_quoted() -> String {
    API_ERROR_SIGNATURES
        .iter()
        .map(|signature| format!("\u{201c}{signature}\u{201d}"))
        .collect::<Vec<_>>()
        .join("\u{3001}")
}

/// `{ ...value }` for the values the decision accepts: an object keeps its own
/// enumerable entries, an array its indices, anything else spreads to `{}`.
pub fn spread_clone(value: &JsValue) -> JsValue {
    match value {
        JsValue::Object(entries) => JsValue::Object(entries.clone()),
        JsValue::Array(items) => JsValue::Object(
            items
                .iter()
                .enumerate()
                .map(|(index, item)| (JsString::from_rust_str(&index.to_string()), item.clone()))
                .collect(),
        ),
        _ => JsValue::object(Vec::<(JsString, JsValue)>::new()),
    }
}

// ---------------------------------------------------------------------------
// Small pure helpers.
// ---------------------------------------------------------------------------

pub(super) fn whitespace_pattern() -> Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| compile(r"[\s.-]+", false)).clone()
}

pub fn normalize_code(value: &Option<JsValue>) -> JsString {
    let text = string_or_empty(value).trim().to_lowercase();
    if text == "-13" {
        return JsString::from_rust_str("exit_13");
    }
    let view = to_unit_view(&text);
    let replaced = whitespace_pattern().replace_all(&view, "_");
    from_unit_view(&replaced).truncate_units(80)
}

pub fn source_message(raw: &JsValue) -> JsValue {
    if matches!(raw, JsValue::String(_)) {
        return raw.clone();
    }
    if !is_object(raw) {
        return text_value("");
    }
    let nested = nested_error(raw);
    let direct = pick_truthy(&[
        get(raw, "message"),
        get(&nested, "message"),
        get(raw, "detail"),
        get(raw, "reason"),
    ]);
    if let Some(value) = direct.as_ref() {
        if truthy(value) && js_to_string(value).trim().to_lowercase() != "error_during_execution" {
            return value.clone();
        }
    }
    if let Some(JsValue::Array(entries)) = get(raw, "errors") {
        let parts: Vec<JsString> = entries
            .iter()
            .map(|entry| string_or_empty(&Some(entry.clone())).trim())
            .filter(|part| !part.is_empty())
            .collect();
        if !parts.is_empty() {
            return JsValue::String(JsString::join(&parts, &JsString::from_rust_str(" | ")));
        }
    }
    match direct {
        Some(value) if truthy_value(&value) => value,
        _ => text_value(""),
    }
}

pub(super) fn code_in(codes: &[&str], code: &JsString) -> bool {
    codes.iter().any(|entry| code == *entry)
}

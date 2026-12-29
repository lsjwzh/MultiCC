use super::*;

// ---------------------------------------------------------------------------
// Time parsing.
// ---------------------------------------------------------------------------

pub fn parse_retry_after(
    value: &Option<JsValue>,
    now: f64,
    date_parse: &dyn Fn(&JsString) -> f64,
) -> Option<f64> {
    let value = value.as_ref()?;
    if matches!(value, JsValue::Null | JsValue::Undefined) || is_empty_string(value) {
        return None;
    }
    let text = js_to_string(value).trim();
    let seconds = js_string_to_number(&text.to_string_lossy());
    if seconds.is_finite() && seconds >= 0.0 {
        return Some(js_round(seconds * 1000.0));
    }
    let at = date_parse(&text);
    if at.is_finite() {
        Some(js_max_zero(at - now))
    } else {
        None
    }
}

pub fn parse_reset(value: &Option<JsValue>, now: f64) -> Option<f64> {
    let number = number_or_null(value)?;
    if number < 0.0 {
        return None;
    }
    let epoch = if number > 1e12 {
        number
    } else if number > 1e9 {
        number * 1000.0
    } else {
        now + number * 1000.0
    };
    Some(js_max_zero(js_round(epoch - now)))
}

pub fn reset_after_from_text(
    value: &Option<JsValue>,
    now: f64,
    date_parse: &dyn Fn(&JsString) -> f64,
) -> Option<f64> {
    let text = string_or_empty(value);
    if text.is_empty() {
        return None;
    }
    static RELATIVE: OnceLock<Regex> = OnceLock::new();
    let relative = RELATIVE.get_or_init(|| compile(RESET_IN_TEXT_SOURCE, true));
    if let Some(captures) = first_captures(relative, &text) {
        let amount = captures
            .first()
            .and_then(|capture| capture.as_ref())
            .map(|capture| js_string_to_number(&capture.to_string_lossy()))
            .unwrap_or(f64::NAN);
        let unit = captures
            .get(1)
            .and_then(|capture| capture.as_ref())
            .map(|capture| {
                let lowered = capture.to_lowercase();
                if lowered.as_units().last() == Some(&(b's' as u16)) {
                    lowered.truncate_units(lowered.len() - 1)
                } else {
                    lowered
                }
            })
            .unwrap_or_default();
        let scale = RESET_UNIT_MS
            .iter()
            .find(|(name, _)| unit == *name)
            .map(|(_, scale)| *scale);
        let scale = scale?;
        if !amount.is_finite() || amount <= 0.0 {
            return None;
        }
        let delay = js_round(amount * scale);
        return if delay > 0.0 && delay <= MAX_PARSED_RESET_MS {
            Some(delay)
        } else {
            None
        };
    }
    static RELATIVE_ZH: OnceLock<Regex> = OnceLock::new();
    let relative_zh = RELATIVE_ZH.get_or_init(|| compile(RESET_IN_ZH_TEXT_SOURCE, true));
    if let Some(captures) = first_captures(relative_zh, &text) {
        if let Some(span) = captures.first().and_then(|capture| capture.as_ref()) {
            let span_str = span.to_string_lossy();
            static PART_ZH: OnceLock<Regex> = OnceLock::new();
            let part_re = PART_ZH.get_or_init(|| {
                Regex::new(r"(\d+)\s*(天|小时|分钟|分|秒)").expect("valid zh reset part regex")
            });
            let mut total_ms = 0.0;
            for cap in part_re.captures_iter(&span_str) {
                let amount = cap[1].parse::<f64>().unwrap_or(0.0);
                let scale = match &cap[2] {
                    "天" => 86_400_000.0,
                    "小时" => 3_600_000.0,
                    "分钟" | "分" => 60_000.0,
                    "秒" => 1_000.0,
                    _ => 0.0,
                };
                total_ms += amount * scale;
            }
            let delay = js_round(total_ms);
            if delay > 0.0 && delay <= MAX_PARSED_RESET_MS {
                return Some(delay);
            }
        }
    }
    static ABSOLUTE: OnceLock<Regex> = OnceLock::new();
    let absolute = ABSOLUTE.get_or_init(|| compile(RESET_AT_TEXT_SOURCE, true));
    let captures = first_captures(absolute, &text)?;
    let captured = captures.first().and_then(|capture| capture.clone())?;
    let at = date_parse(&captured);
    if !at.is_finite() {
        return None;
    }
    let delay = js_round(at - now);
    if delay > 0.0 && delay <= MAX_PARSED_RESET_MS {
        Some(delay)
    } else {
        None
    }
}

pub fn http_status_of(raw: &JsValue) -> Option<JsValue> {
    if !is_object(raw) {
        return None;
    }
    let nested = nested_error(raw);
    let value = pick_nullish(&[
        get(raw, "httpStatus"),
        get(raw, "statusCode"),
        get(raw, "status"),
        get(&nested, "httpStatus"),
        get(&nested, "statusCode"),
        get(&nested, "status"),
    ]);
    let number = number_or_null(&value)?;
    if (100.0..=599.0).contains(&number) {
        Some(JsValue::Number(js_round(number)))
    } else {
        None
    }
}

pub fn header_value(headers: &Option<JsValue>, name: &str) -> Option<JsValue> {
    let headers = headers.as_ref()?;
    if !truthy_value(headers) {
        return None;
    }
    let wanted = name.to_lowercase();
    match headers {
        JsValue::Object(entries) => entries
            .iter()
            .find(|(key, _)| key.to_lowercase() == wanted)
            .map(|(_, value)| value.clone()),
        JsValue::Array(items) => items
            .iter()
            .enumerate()
            .find(|(index, _)| index.to_string() == wanted)
            .map(|(_, value)| value.clone()),
        _ => None,
    }
}

pub fn retry_after_of(
    raw: &JsValue,
    now: f64,
    date_parse: &dyn Fn(&JsString) -> f64,
) -> Option<f64> {
    if !is_object(raw) {
        return None;
    }
    if let Some(number) = number_or_null(&get(raw, "retryAfterMs")) {
        return Some(js_max_zero(js_round(number)));
    }
    let raw_error = get(raw, "error").unwrap_or(JsValue::Undefined);
    let from_error = if truthy_value(&raw_error) {
        get(&raw_error, "headers")
    } else {
        Some(raw_error)
    };
    let headers = pick_truthy(&[get(raw, "headers"), from_error]);
    let retry_after = pick_nullish(&[
        get(raw, "retryAfter"),
        header_value(&headers, "retry-after"),
    ]);
    if let Some(direct) = parse_retry_after(&retry_after, now, date_parse) {
        return Some(direct);
    }
    let reset = pick_nullish(&[
        get(raw, "resetAt"),
        get(raw, "rateLimitReset"),
        header_value(&headers, "x-ratelimit-reset"),
        header_value(&headers, "ratelimit-reset"),
    ]);
    parse_reset(&reset, now)
}

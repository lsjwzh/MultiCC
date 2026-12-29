use super::*;

// ---------------------------------------------------------------------------
// Envelope detection.
// ---------------------------------------------------------------------------

pub(super) fn is_quota_guard_json(text: &JsString) -> bool {
    if text.code_unit_at(0) != Some(b'{' as u16) {
        return false;
    }
    static CODE: OnceLock<Regex> = OnceLock::new();
    static ERROR: OnceLock<Regex> = OnceLock::new();
    let code = CODE.get_or_init(|| compile(QUOTA_GUARD_CODE_SOURCE, true));
    let error = ERROR.get_or_init(|| compile(QUOTA_GUARD_ERROR_SOURCE, true));
    let view = to_unit_view(text);
    code.is_match(&view) || error.is_match(&view)
}

pub(super) fn is_error_only_text_js(text: &JsString) -> bool {
    if text.is_empty() || text.len() > 600 {
        return false;
    }
    static PREFIX: OnceLock<Regex> = OnceLock::new();
    let prefix = PREFIX.get_or_init(|| compile(ERROR_ONLY_PREFIX_SOURCE, true));
    prefix.is_match(&to_unit_view(text)) || is_quota_guard_json(text)
}

pub fn is_error_only_text(value: &JsValue) -> bool {
    let text = string_or_empty(&Some(value.clone())).trim();
    is_error_only_text_js(&text)
}

pub(super) fn envelope_source(provider: &Option<JsValue>) -> &'static str {
    let name = provider_or_claude(provider).to_lowercase();
    match name.to_string_lossy().as_str() {
        "qoder" => "qoder_result",
        "codex" => "codex_event",
        "opencode" => "opencode_event",
        "zcode" => "zcode_event",
        "kimi" => "kimi_event",
        "codebuddy" => "codebuddy_result",
        "dsh" => "dsh_event",
        "grok" => "grok_event",
        "agy" => "agy_event",
        "commandcode" => "commandcode_event",
        "pi" => "pi_event",
        "builtin" => "builtin_event",
        _ => "claude_result",
    }
}

pub fn envelope_source_for(provider: &JsValue) -> JsString {
    JsString::from_rust_str(envelope_source(&Some(provider.clone())))
}

pub(super) fn envelope_http_status(message: &JsValue) -> Option<f64> {
    let text = string_or_empty(&Some(message.clone()));
    static RE: OnceLock<Regex> = OnceLock::new();
    let regex = RE.get_or_init(|| compile(ENVELOPE_STATUS_SOURCE, false));
    let captures = first_captures(regex, &text)?;
    let captured = captures.first().and_then(|capture| capture.clone())?;
    let status = js_string_to_number(&captured.to_string_lossy());
    if (400.0..=599.0).contains(&status) {
        Some(status)
    } else {
        None
    }
}

pub(super) fn boundary_unit(unit: u16) -> bool {
    matches!(
        unit,
        0x000A
            | 0x3002
            | 0xFF1A
            | 0x003A
            | 0xFF1B
            | 0x003B
            | 0x002E
            | 0x0021
            | 0x003F
            | 0x0028
            | 0x0029
            | 0xFF08
            | 0xFF09
            | 0x300D
            | 0x300F
            | 0x201D
            | 0x2019
            | 0x0022
    )
}

pub(super) fn seam_unit(unit: u16) -> bool {
    matches!(unit, 0x000A | 0x3002 | 0xFF1A | 0x003A | 0xFF1B | 0x003B)
}

pub(super) fn sentence_punct(unit: u16) -> bool {
    matches!(unit, 0x3002 | 0xFF01 | 0xFF1F)
}

pub(super) fn envelope_content_allowed(head: &JsString, content: &JsString) -> bool {
    if content.len() > TRAILING_ENVELOPE_MAX_CONTENT {
        return false;
    }
    if content.as_units().contains(&(b'\n' as u16)) {
        return false;
    }
    let mut combined = head.clone();
    combined.push(content);
    let strong = {
        static STRONG: OnceLock<Vec<Regex>> = OnceLock::new();
        compiled(&STRONG, &STRONG_HEAD_SOURCES, true)
            .iter()
            .any(|regex| regex.is_match(&to_unit_view(&combined)))
    };
    let units = content.as_units();
    let trailing_start = units
        .iter()
        .rposition(|unit| !sentence_punct(*unit))
        .map_or(0, |index| index + 1);
    let body = if trailing_start < units.len() {
        let prefix_has_ascii = units[..trailing_start]
            .iter()
            .any(|unit| matches!(*unit, 0x002E | 0x0021 | 0x003F));
        if !strong || prefix_has_ascii {
            return false;
        }
        content.truncate_units(trailing_start)
    } else {
        content.clone()
    };
    let mut depth: i32 = 0;
    for unit in body.as_units() {
        if *unit == b'[' as u16 {
            depth += 1;
        } else if *unit == b']' as u16 {
            if depth > 0 {
                depth -= 1;
            }
        } else if depth == 0 && sentence_punct(*unit) {
            return false;
        }
    }
    depth == 0
}

pub(super) fn find_trailing_envelope_unit(text: &JsString, end: usize) -> Option<usize> {
    let floor = end.saturating_sub(TRAILING_ENVELOPE_TAIL_WINDOW);
    let slice = text.slice_units(floor, end);
    let units = slice.as_units();
    let mut content_end = units.len();
    while content_end > 0 && is_js_whitespace(units[content_end - 1]) {
        content_end -= 1;
    }
    if content_end == 0 {
        return None;
    }
    static HEAD: OnceLock<Regex> = OnceLock::new();
    let head = HEAD.get_or_init(|| compile(TRAILING_ENVELOPE_HEAD_SOURCE, true));
    let view = to_unit_view(&slice);
    for found in head.find_iter(&view) {
        if found.as_str().is_empty() {
            continue;
        }
        let start = view[..found.start()].chars().count();
        let matched = from_unit_view(found.as_str());
        let content_start = start + matched.len();
        if content_start > content_end {
            return None;
        }
        let content = slice.slice_units(content_start, content_end);
        if envelope_content_allowed(&matched, &content) {
            return Some(floor + start);
        }
    }
    None
}

pub(super) struct Chain {
    pub(super) body: JsString,
    pub(super) envelope: JsString,
    pub(super) envelope_count: usize,
}

pub(super) fn peel_trailing_envelope_chain(text: &JsString) -> Option<Chain> {
    let end = text.len();
    let mut cursor = end;
    let mut accepted: Option<Chain> = None;
    for peeled in 0..MAX_TRAILING_ENVELOPE_CHAIN {
        let unit_start = match find_trailing_envelope_unit(text, cursor) {
            Some(start) if start < cursor => start,
            _ => return accepted,
        };
        let mut before = unit_start as isize - 1;
        let mut line_start = false;
        while before >= 0 && is_js_whitespace(text.code_unit_at(before as usize).unwrap()) {
            if text.code_unit_at(before as usize) == Some(b'\n' as u16) {
                line_start = true;
            }
            before -= 1;
        }
        if before < 0 {
            return Some(Chain {
                body: JsString::new(),
                envelope: text.trim(),
                envelope_count: peeled + 1,
            });
        }
        if !line_start && !boundary_unit(text.code_unit_at(before as usize).unwrap()) {
            return accepted;
        }
        accepted = Some(Chain {
            body: text.slice_units(0, unit_start).trim(),
            envelope: text.slice_units(unit_start, end).trim(),
            envelope_count: peeled + 1,
        });
        cursor = before as usize + 1;
    }
    None
}

pub(super) fn looks_like_json_document(text: &JsString) -> bool {
    let first = text.code_unit_at(0);
    if first != Some(b'{' as u16) && first != Some(b'[' as u16) {
        return false;
    }
    crate::js::json_parse(&text.to_string_lossy()).is_ok()
}

pub(super) fn split_trailing_envelope_value(text: &JsString) -> Option<JsValue> {
    if text.is_empty() || is_error_only_text_js(text) {
        return None;
    }
    if looks_like_json_document(text) {
        return None;
    }
    let chain = peel_trailing_envelope_chain(text)?;
    if chain.body.is_empty() {
        return None;
    }
    if chain.envelope_count > 1 {
        return Some(js_object(vec![
            ("body", string_value(chain.body)),
            ("envelope", string_value(chain.envelope)),
        ]));
    }
    let last = chain.body.as_units().last().copied();
    let body = match last {
        Some(unit) if seam_unit(unit) => chain.body.truncate_units(chain.body.len() - 1).trim(),
        _ => chain.body,
    };
    Some(js_object(vec![
        ("body", string_value(body)),
        ("envelope", string_value(chain.envelope)),
    ]))
}

pub fn split_trailing_error_envelope(value: &JsValue) -> JsValue {
    let text = string_or_empty(&Some(value.clone())).trim();
    split_trailing_envelope_value(&text).unwrap_or(JsValue::Null)
}

pub(super) fn envelope_entry(
    provider: &Option<JsValue>,
    message: JsString,
    http_status: Option<f64>,
    body: JsValue,
) -> JsValue {
    let provider_name = provider_or_claude(provider).to_lowercase();
    js_object(vec![
        ("source", text_value(envelope_source(provider))),
        ("provider", string_value(provider_name)),
        ("message", string_value(message)),
        ("httpStatus", optional_number(http_status)),
        ("body", body),
    ])
}

pub fn detect_error_envelope(provider: &JsValue, text: &JsValue) -> JsValue {
    let provider = Some(provider.clone());
    let trimmed = string_or_empty(&Some(text.clone())).trim();
    if trimmed.is_empty() {
        return JsValue::Null;
    }
    if is_error_only_text_js(&trimmed) {
        return envelope_entry(
            &provider,
            trimmed.clone(),
            envelope_http_status(&JsValue::String(trimmed)),
            JsValue::Null,
        );
    }
    match split_trailing_envelope_value(&trimmed) {
        None => match peel_trailing_envelope_chain(&trimmed) {
            Some(chain) if chain.body.is_empty() => envelope_entry(
                &provider,
                trimmed.clone(),
                envelope_http_status(&JsValue::String(trimmed)),
                JsValue::Null,
            ),
            _ => JsValue::Null,
        },
        Some(split) => {
            let envelope = get(&split, "envelope").unwrap_or(JsValue::Undefined);
            let body = get(&split, "body").unwrap_or(JsValue::Undefined);
            let status = envelope_http_status(&envelope);
            envelope_entry(&provider, js_to_string(&envelope), status, body)
        }
    }
}

pub fn claude_error_envelope(provider: &JsValue, text: &JsValue) -> JsValue {
    if !is_error_only_text(text) {
        return JsValue::Null;
    }
    let message = js_to_string(text).trim();
    static COMPILED: OnceLock<Vec<Regex>> = OnceLock::new();
    let sources: [&str; 5] = CLAUDE_ERROR_ENVELOPE_CODES.map(|(_, source)| source);
    let regexes = compiled(&COMPILED, &sources, true);
    for (index, (code, _)) in CLAUDE_ERROR_ENVELOPE_CODES.iter().enumerate() {
        if regexes[index].is_match(&to_unit_view(&message)) {
            let provider_option = Some(provider.clone());
            let provider_name = provider_or_claude(&provider_option).to_lowercase();
            return js_object(vec![
                ("source", text_value(envelope_source(&provider_option))),
                ("provider", string_value(provider_name)),
                ("code", text_value(code)),
                ("message", string_value(message)),
            ]);
        }
    }
    JsValue::Null
}

pub(super) fn strip_ansi_csi(text: &str) -> String {
    if !text.contains('\x1b') {
        return text.to_owned();
    }
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'[' {
            i += 2;
            while i < bytes.len() && (0x30..=0x3f).contains(&bytes[i]) {
                i += 1;
            }
            while i < bytes.len() && (0x20..=0x2f).contains(&bytes[i]) {
                i += 1;
            }
            if i < bytes.len() && (0x40..=0x7e).contains(&bytes[i]) {
                i += 1;
            }
            continue;
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

pub fn is_known_harmless_stderr_line(value: &JsValue) -> bool {
    let raw = string_or_empty(&Some(value.clone())).to_string_lossy();
    let cleaned = strip_ansi_csi(&raw);
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return true;
    }
    let text = JsString::from_rust_str(trimmed);
    static COMPILED: OnceLock<Vec<Regex>> = OnceLock::new();
    let regexes = compiled(&COMPILED, &HARMLESS_STDERR_LINE_SOURCES, true);
    any_match(regexes, &text)
}

pub fn clean_stderr_tail(raw: &str) -> String {
    let mut kept = Vec::new();
    for line in raw.lines() {
        let cleaned = strip_ansi_csi(line);
        let trimmed = cleaned.trim();
        if trimmed.is_empty()
            || is_known_harmless_stderr_line(&JsValue::String(JsString::from_rust_str(trimmed)))
        {
            continue;
        }
        kept.push(trimmed.to_owned());
    }
    kept.join("\n")
}

pub(super) fn normalize_error_echo(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_ws = false;
    for ch in text.trim().chars() {
        let mapped = match ch {
            '：' => ':',
            '（' => '(',
            '）' => ')',
            c if c.is_whitespace() => {
                if !in_ws {
                    out.push(' ');
                    in_ws = true;
                }
                continue;
            }
            c => c,
        };
        in_ws = false;
        out.push(mapped);
    }
    out
}

pub(super) fn leading_http_error_status(text: &str) -> Option<u16> {
    let bytes = text.as_bytes();
    if bytes.len() < 4 || !bytes[..3].iter().all(u8::is_ascii_digit) {
        return None;
    }
    let status = text[..3].parse::<u16>().ok()?;
    if !(400..=599).contains(&status) {
        return None;
    }
    text[3..]
        .starts_with(|c: char| c.is_whitespace() || matches!(c, ':' | '：' | '-' | '/'))
        .then_some(status)
}

pub(super) fn is_trivial_error_affix(affix: &str) -> bool {
    let trimmed = affix.trim();
    if trimmed.is_empty() {
        return true;
    }
    // Allow only pure punctuation or a parenthesized/bracketed ID suffix such as "(req/sess)".
    let stripped = trimmed
        .trim_matches(|c: char| matches!(c, '(' | ')' | '[' | ']' | ':' | '-' | '.' | ',' | ';'));
    if stripped.is_empty() {
        return true;
    }
    (trimmed.starts_with('(') && trimmed.ends_with(')')
        || trimmed.starts_with('[') && trimmed.ends_with(']'))
        && !stripped.contains(char::is_whitespace)
}

/// Returns `true` when `output` observed before any tool execution on a failed
/// attempt is purely an echoed upstream error rather than real assistant prose.
///
/// Any CLI that surfaces upstream errors (e.g. HTTP 429 quota exhausted, 502
/// TLS/gateway failures, `API Error: ...` envelopes, or JSON error payloads) as
/// ordinary assistant text before returning a failed turn outcome is detected
/// uniformly here instead of relying on per-CLI stream heuristics.
pub fn is_pure_error_echo(provider: &str, output: &str, explicit_error: Option<&str>) -> bool {
    let trimmed = output.trim();
    if trimmed.is_empty() {
        return false;
    }
    let norm_out = normalize_error_echo(trimmed);
    if let Some(err) = explicit_error.map(str::trim).filter(|s| !s.is_empty()) {
        let norm_err = normalize_error_echo(err);
        if !norm_err.is_empty() {
            if norm_out == norm_err {
                return true;
            }
            // Output is a prefix/suffix slice of the explicit error itself
            // (e.g. `explicit_error` wrapped the echoed text with "API Error: "
            // or a trailing exit-code line): 100% of `output` comes from the error.
            if norm_out.len() < norm_err.len()
                && norm_out.len() >= 12
                && (norm_err.starts_with(norm_out.as_str())
                    || norm_err.ends_with(norm_out.as_str()))
            {
                return true;
            }
            // Output wraps `explicit_error` only with a trivial ID/punctuation
            // suffix (never arbitrary prose prefix before the error).
            if let Some(suffix) = norm_out.strip_prefix(norm_err.as_str()) {
                if is_trivial_error_affix(suffix) {
                    return true;
                }
            }
        }
    }
    let envelope = detect_error_envelope(&JsValue::from(provider), &JsValue::from(trimmed));
    if matches!(envelope, JsValue::Object(_))
        && envelope.get("body").is_none_or(|body| {
            body.is_nullish()
                || matches!(body, JsValue::String(s) if s.to_string_lossy().trim().is_empty())
        })
    {
        return true;
    }
    if trimmed.len() <= 600 && !trimmed.contains('\n') {
        if let Some(status) = leading_http_error_status(trimmed) {
            let after_status = trimmed[3..].trim_start_matches(|c: char| {
                c.is_whitespace() || matches!(c, ':' | '：' | '-' | '/')
            });
            let after_val = JsValue::from(after_status);
            let has_fault_phrase = text_fallback_category(&after_val) != "unknown"
                || explicit_error
                    .and_then(|err| envelope_http_status(&JsValue::from(err)))
                    .is_some_and(|err_status| err_status as u16 == status);
            if has_fault_phrase {
                return true;
            }
        }
    }
    false
}

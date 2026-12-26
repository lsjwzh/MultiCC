// ---------------------------------------------------------------------------
// Content-Disposition (content-disposition 0.5.4)
// ---------------------------------------------------------------------------

/// A path separator for this platform's `path` module: `/`, and on win32
/// also `\\` (`path.basename` accepts both; `path.normalize` turns `/` into
/// `\\` before send splits on `path.sep`).
pub(super) fn is_separator(c: char) -> bool {
    c == '/' || (cfg!(windows) && c == '\\')
}

/// `path.basename` (the absolute paths the route hands over carry no drive
/// letter edge cases on win32 beyond the separators).
pub(super) fn posix_basename(path: &str) -> &str {
    if path.is_empty() {
        return "";
    }
    let trimmed = path.trim_end_matches(is_separator);
    if trimmed.is_empty() {
        // `path.basename("/")` is "", not "/".
        return "";
    }
    match trimmed.rfind(is_separator) {
        Some(i) => &trimmed[i + 1..],
        None => trimmed,
    }
}

/// `TEXT_REGEXP = /^[\x20-\x7e\x80-\xff]+$/` — safe inside a quoted string.
pub(super) fn is_text(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|c| matches!(c, '\u{20}'..='\u{7e}' | '\u{80}'..='\u{ff}'))
}

/// `getlatin1`: replaces every code unit outside `[\x20-\x7e\xa0-\xff]` with `?`.
///
/// Operates per UTF-16 code unit, so a non-BMP character becomes two `?`.
pub(super) fn latin1_fallback(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        if matches!(c, '\u{20}'..='\u{7e}' | '\u{a0}'..='\u{ff}') {
            out.push(c);
        } else {
            out.push('?');
            if (c as u32) > 0xffff {
                out.push('?');
            }
        }
    }
    out
}

/// `HEX_ESCAPE_REGEXP = /%[0-9A-Fa-f]{2}/`
pub(super) fn has_hex_escape(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes
        .windows(3)
        .any(|w| w[0] == b'%' && w[1].is_ascii_hexdigit() && w[2].is_ascii_hexdigit())
}

/// `qstring`: double quote the value, backslash-escaping `\` and `"`.
pub(super) fn qstring(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        if c == '"' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// `encodeURIComponent`'s unreserved set.
pub(super) fn uri_component_unreserved(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '!' | '~' | '*' | '\'' | '(' | ')')
}

/// `ustring`: RFC 5987 UTF-8 percent encoding.
pub(super) fn ustring(value: &str) -> String {
    let mut out = String::from("UTF-8''");
    for c in value.chars() {
        if uri_component_unreserved(c) && !matches!(c, '*' | '\'' | '(' | ')') {
            out.push(c);
            continue;
        }
        let mut buf = [0u8; 4];
        for byte in c.encode_utf8(&mut buf).as_bytes() {
            out.push('%');
            out.push(
                char::from_digit(u32::from(*byte) >> 4, 16)
                    .unwrap()
                    .to_ascii_uppercase(),
            );
            out.push(
                char::from_digit(u32::from(*byte) & 0xf, 16)
                    .unwrap()
                    .to_ascii_uppercase(),
            );
        }
    }
    out
}

/// `contentDisposition(path, {type: 'attachment', fallback: true})` — the exact
/// Express `res.download()` call — as the bytes Node writes on the wire
/// (latin1, one byte per code unit).
pub fn attachment_disposition(path: &str) -> Vec<u8> {
    let name = posix_basename(path);
    let quoted = is_text(name);
    let fallback_name = latin1_fallback(name);
    let has_fallback = fallback_name != name;

    let mut header = String::from("attachment");
    // Object.keys(params).sort(): "filename" sorts before "filename*".
    if quoted || has_fallback {
        let value = if has_fallback { &fallback_name } else { name };
        header.push_str("; filename=");
        header.push_str(&qstring(value));
    }
    if has_fallback || !quoted || has_hex_escape(name) {
        header.push_str("; filename*=");
        header.push_str(&ustring(name));
    }
    header.chars().map(|c| c as u32 as u8).collect()
}

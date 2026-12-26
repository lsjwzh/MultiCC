use super::*;

// ---------------------------------------------------------------------------
// Response planning
// ---------------------------------------------------------------------------

/// One header exactly as Node would write it on the wire.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    /// Header name, spelled as send / Express spell it.
    pub name: String,
    /// Header value bytes (latin1; one byte per JS code unit).
    pub value: Vec<u8>,
}

impl Header {
    pub fn new(name: &str, value: &str) -> Self {
        Header {
            name: name.to_string(),
            value: value.as_bytes().to_vec(),
        }
    }

    pub fn bytes(name: &str, value: Vec<u8>) -> Self {
        Header {
            name: name.to_string(),
            value,
        }
    }
}

/// Everything the caller needs to write the response.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SendPlan {
    /// A 200 (whole file) or 206 (single range) response.
    ///
    /// Stream `content_length` bytes starting at `start`; `end` is the inclusive
    /// last byte offset and equals `start` when `content_length` is 0. When
    /// `head_only` is set (request method `HEAD`) the headers are written with
    /// no body.
    File {
        status: u16,
        headers: Vec<Header>,
        start: u64,
        end: u64,
        content_length: u64,
        head_only: bool,
    },
    /// A 304 response: the headers after `removeContentHeaderFields`, no body.
    NotModified { status: u16, headers: Vec<Header> },
    /// `send` raised an error: the ordered headers already set on `res` at that
    /// moment (for a 416 this includes `Content-Range: bytes */<size>`). The
    /// caller's Express error handler writes the JSON body and may overwrite
    /// `Content-Type` / set `Content-Length` / `ETag`.
    Error { status: u16, headers: Vec<Header> },
}

/// Truthiness of a JS header value (the empty string is falsy).
pub(super) fn truthy(value: Option<&String>) -> Option<&str> {
    value.map(String::as_str).filter(|v| !v.is_empty())
}

/// `parseTokenList` from send 0.19.2 (drops empty tokens).
pub(super) fn parse_token_list_send(value: &str) -> Vec<&str> {
    let bytes = value.as_bytes();
    let (mut start, mut end) = (0usize, 0usize);
    let mut list = Vec::new();
    for (i, byte) in bytes.iter().enumerate() {
        match byte {
            0x20 => {
                if start == end {
                    start = i + 1;
                    end = i + 1;
                }
            }
            0x2c => {
                if start != end {
                    list.push(&value[start..end]);
                }
                start = i + 1;
                end = i + 1;
            }
            _ => end = i + 1,
        }
    }
    if start != end {
        list.push(&value[start..end]);
    }
    list
}

/// `parseTokenList` from fresh 0.5.2 (keeps empty tokens).
pub(super) fn parse_token_list_fresh(value: &str) -> Vec<&str> {
    let bytes = value.as_bytes();
    let (mut start, mut end) = (0usize, 0usize);
    let mut list = Vec::new();
    for (i, byte) in bytes.iter().enumerate() {
        match byte {
            0x20 => {
                if start == end {
                    start = i + 1;
                    end = i + 1;
                }
            }
            0x2c => {
                list.push(&value[start..end]);
                start = i + 1;
                end = i + 1;
            }
            _ => end = i + 1,
        }
    }
    list.push(&value[start..end]);
    list
}

/// send 0.19.2 `isPreconditionFailure` (the response ETag is always present).
pub(super) fn precondition_failure_with(
    if_match: Option<&str>,
    unmodified_since: Option<&str>,
    etag_value: &str,
    last_modified: &str,
) -> bool {
    if let Some(match_value) = if_match {
        if match_value == "*" {
            return false;
        }
        let weak = format!("W/{etag_value}");
        return parse_token_list_send(match_value).iter().all(|token| {
            *token != etag_value && *token != weak && format!("W/{token}") != etag_value
        });
    }
    if let Some(since) = unmodified_since {
        if let Some(unmodified_since_ms) = parse_http_date(since) {
            let last_modified_ms = parse_http_date(last_modified).unwrap_or(f64::NAN);
            return last_modified_ms.is_nan() || last_modified_ms > unmodified_since_ms;
        }
    }
    false
}

/// fresh 0.5.2 `fresh()`.
pub(super) fn is_fresh(
    modified_since: Option<&str>,
    none_match: Option<&str>,
    cache_control: Option<&str>,
    etag_value: &str,
    last_modified: &str,
) -> bool {
    if modified_since.is_none() && none_match.is_none() {
        return false;
    }
    if let Some(cache_control) = cache_control {
        if has_no_cache(cache_control) {
            return false;
        }
    }
    if let Some(none_match) = none_match {
        if none_match != "*" {
            let weak = format!("W/{etag_value}");
            let matched = parse_token_list_fresh(none_match).iter().any(|token| {
                *token == etag_value || *token == weak || format!("W/{token}") == etag_value
            });
            if !matched {
                return false;
            }
        }
    }
    if let Some(modified_since) = modified_since {
        let fresh = match (
            parse_http_date(last_modified),
            parse_http_date(modified_since),
        ) {
            (Some(a), Some(b)) => a <= b,
            _ => false,
        };
        if !fresh {
            return false;
        }
    }
    true
}

/// `CACHE_CONTROL_NO_CACHE_REGEXP = /(?:^|,)\s*?no-cache\s*?(?:,|$)/`
pub(super) fn has_no_cache(value: &str) -> bool {
    let chars: Vec<char> = value.chars().collect();
    let needle: Vec<char> = "no-cache".chars().collect();
    if chars.len() < needle.len() {
        return false;
    }
    for i in 0..=chars.len() - needle.len() {
        if chars[i..i + needle.len()] != needle[..] {
            continue;
        }
        let mut before = i;
        while before > 0 && js_whitespace(chars[before - 1]) {
            before -= 1;
        }
        if !(before == 0 || chars[before - 1] == ',') {
            continue;
        }
        let mut after = i + needle.len();
        while after < chars.len() && js_whitespace(chars[after]) {
            after += 1;
        }
        if after == chars.len() || chars[after] == ',' {
            return true;
        }
    }
    false
}

/// `parseInt(value, 10)`.
pub(super) fn js_parse_int(value: &str) -> f64 {
    let chars: Vec<char> = value.chars().collect();
    let mut i = 0usize;
    while i < chars.len() && js_whitespace(chars[i]) {
        i += 1;
    }
    let mut negative = false;
    if i < chars.len() && (chars[i] == '+' || chars[i] == '-') {
        negative = chars[i] == '-';
        i += 1;
    }
    let start = i;
    let mut result = 0.0f64;
    while i < chars.len() && chars[i].is_ascii_digit() {
        result = result * 10.0 + f64::from(chars[i] as u8 - b'0');
        i += 1;
    }
    if i == start {
        return f64::NAN;
    }
    if negative {
        -result
    } else {
        result
    }
}

/// A single satisfiable byte range, inclusive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ByteRange {
    pub start: u64,
    pub end: u64,
}

/// Outcome of range-parser 1.2.1.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ParsedRange {
    /// `-1`
    Unsatisfiable,
    /// `-2`
    Invalid,
    Ranges(Vec<ByteRange>),
}

/// range-parser 1.2.1 `parseRange(size, str, {combine: true})`.
pub(super) fn parse_range(size: f64, value: &str) -> ParsedRange {
    let index = match value.find('=') {
        Some(index) => index,
        None => return ParsedRange::Invalid,
    };
    let mut ranges: Vec<(f64, f64)> = Vec::new();
    for part in value[index + 1..].split(',') {
        let mut fields = part.split('-');
        let mut start = js_parse_int(fields.next().unwrap_or(""));
        let mut end = js_parse_int(fields.next().unwrap_or(""));
        if start.is_nan() {
            start = size - end;
            end = size - 1.0;
        } else if end.is_nan() {
            end = size - 1.0;
        }
        if end > size - 1.0 {
            end = size - 1.0;
        }
        if start.is_nan() || end.is_nan() || start > end || start < 0.0 {
            continue;
        }
        ranges.push((start, end));
    }
    if ranges.is_empty() {
        return ParsedRange::Unsatisfiable;
    }

    // combineRanges: sort by start (stable), merge overlapping/adjacent, then
    // restore the original order.
    let mut ordered: Vec<(f64, f64, usize)> = ranges
        .iter()
        .enumerate()
        .map(|(index, &(start, end))| (start, end, index))
        .collect();
    ordered.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
    let mut j = 0usize;
    for i in 1..ordered.len() {
        let range = ordered[i];
        if range.0 > ordered[j].1 + 1.0 {
            j += 1;
            ordered[j] = range;
        } else if range.1 > ordered[j].1 {
            ordered[j].1 = range.1;
            ordered[j].2 = ordered[j].2.min(range.2);
        }
    }
    ordered.truncate(j + 1);
    ordered.sort_by_key(|range| range.2);

    ParsedRange::Ranges(
        ordered
            .into_iter()
            .map(|(start, end, _)| ByteRange {
                start: start as u64,
                end: end as u64,
            })
            .collect(),
    )
}

/// `BYTES_RANGE_REGEXP = /^ *bytes=/`
pub(super) fn is_bytes_range(value: &str) -> bool {
    value.trim_start_matches(' ').starts_with("bytes=")
}

/// send 0.19.2 `isRangeFresh`.
pub(super) fn is_range_fresh(
    if_range: Option<&str>,
    etag_value: &str,
    last_modified: &str,
) -> bool {
    let Some(if_range) = if_range else {
        return true;
    };
    if if_range.contains('"') {
        return if_range.contains(etag_value);
    }
    match (parse_http_date(last_modified), parse_http_date(if_range)) {
        (Some(a), Some(b)) => a <= b,
        _ => false,
    }
}

/// `removeContentHeaderFields`: strips exactly these five (Content-Location and
/// Content-Disposition survive).
pub(super) fn is_content_header_field(name: &str) -> bool {
    matches!(
        name,
        "Content-Encoding"
            | "Content-Language"
            | "Content-Length"
            | "Content-Range"
            | "Content-Type"
    )
}

/// Reproduces the response `send` leaves on `res` for an already-resolved
/// absolute path to a regular file, `method` being the request method and
/// `header` a lower-case-name request-header lookup.
///
/// `attachment` selects Express `res.download()` (`true`), which injects
/// `Content-Disposition` through `send`'s `headers` event before `Accept-Ranges`.
pub fn plan(
    path: &str,
    stat: &FileStat,
    method: &str,
    header: &dyn Fn(&str) -> Option<String>,
    attachment: bool,
) -> SendPlan {
    let preset = if attachment {
        vec![Header::bytes(
            "Content-Disposition",
            attachment_disposition(path),
        )]
    } else {
        Vec::new()
    };
    plan_with_preset(path, stat, method, header, &preset)
}

/// Whether a header name is already on the response (`res.getHeader` is
/// case-insensitive).
pub(super) fn already_set(headers: &[Header], name: &str) -> bool {
    headers
        .iter()
        .any(|field| field.name.eq_ignore_ascii_case(name))
}

/// The value currently on the response, as JS would read it back.
pub(super) fn current_value(headers: &[Header], name: &str) -> String {
    headers
        .iter()
        .find(|field| field.name.eq_ignore_ascii_case(name))
        .map(|field| String::from_utf8_lossy(&field.value).into_owned())
        .unwrap_or_default()
}

/// [`plan`] for a mount whose `serve-static` `setHeaders` hook already set
/// headers. The hook runs as send's `'headers'` event, i.e. before every send
/// default, and each default is guarded by "not already set" — so a preset
/// name wins, and the conditional/range checks read the preset's `ETag` and
/// `Last-Modified` through `res.getHeader`.
pub fn plan_with_preset(
    path: &str,
    stat: &FileStat,
    method: &str,
    header: &dyn Fn(&str) -> Option<String>,
    preset: &[Header],
) -> SendPlan {
    // send's legacy dotfile branch with `root: null` and `hidden: false`:
    // only the last path part decides, and it yields `404` before any header.
    let last_part = match path.rfind(is_separator) {
        Some(index) => &path[index + 1..],
        None => path,
    };
    if last_part.len() > 1 && last_part.starts_with('.') {
        return SendPlan::Error {
            status: 404,
            headers: Vec::new(),
        };
    }

    let mtime = node_mtime(stat);

    let mut headers: Vec<Header> = preset.to_vec();
    if !already_set(&headers, "Accept-Ranges") {
        headers.push(Header::new("Accept-Ranges", "bytes"));
    }
    if !already_set(&headers, "Cache-Control") {
        headers.push(Header::new("Cache-Control", "public, max-age=0"));
    }
    if !already_set(&headers, "Last-Modified") {
        headers.push(Header::new("Last-Modified", &utc_string(mtime)));
    }
    if !already_set(&headers, "ETag") {
        headers.push(Header::new("ETag", &etag(stat)));
    }
    if !already_set(&headers, "Content-Type") {
        headers.push(Header::new("Content-Type", &content_type(path)));
    }
    let last_modified = current_value(&headers, "Last-Modified");
    let etag_value = current_value(&headers, "ETag");

    let if_match = header("if-match");
    let if_unmodified_since = header("if-unmodified-since");
    let if_none_match = header("if-none-match");
    let if_modified_since = header("if-modified-since");
    let if_range = header("if-range");
    let cache_control = header("cache-control");

    let conditional = truthy(if_match.as_ref()).is_some()
        || truthy(if_unmodified_since.as_ref()).is_some()
        || truthy(if_none_match.as_ref()).is_some()
        || truthy(if_modified_since.as_ref()).is_some();

    if conditional {
        if precondition_failure_with(
            truthy(if_match.as_ref()),
            truthy(if_unmodified_since.as_ref()),
            &etag_value,
            &last_modified,
        ) {
            return SendPlan::Error {
                status: 412,
                headers,
            };
        }
        // isCachable() is always true for the default 200 status.
        if is_fresh(
            truthy(if_modified_since.as_ref()),
            truthy(if_none_match.as_ref()),
            truthy(cache_control.as_ref()),
            &etag_value,
            &last_modified,
        ) {
            headers.retain(|field| !is_content_header_field(&field.name));
            return SendPlan::NotModified {
                status: 304,
                headers,
            };
        }
    }

    let mut status = 200u16;
    let mut start = 0u64;
    let mut len = stat.size;
    let ranges_enabled = !current_value(&headers, "Accept-Ranges")
        .trim()
        .eq_ignore_ascii_case("none");

    if ranges_enabled {
        if let Some(range_header) = header("range").as_deref().filter(|v| !v.is_empty()) {
            if is_bytes_range(range_header) {
                let mut parsed = parse_range(len as f64, range_header);
                if !is_range_fresh(truthy(if_range.as_ref()), &etag_value, &last_modified) {
                    parsed = ParsedRange::Invalid;
                }
                match parsed {
                    ParsedRange::Unsatisfiable => {
                        headers.push(Header::new("Content-Range", &format!("bytes */{len}")));
                        return SendPlan::Error {
                            status: 416,
                            headers,
                        };
                    }
                    ParsedRange::Invalid => {}
                    ParsedRange::Ranges(ranges) if ranges.len() == 1 => {
                        let range = ranges[0];
                        status = 206;
                        headers.push(Header::new(
                            "Content-Range",
                            &format!("bytes {}-{}/{}", range.start, range.end, len),
                        ));
                        start += range.start;
                        len = range.end - range.start + 1;
                    }
                    ParsedRange::Ranges(_) => {}
                }
            }
        }
    }

    let end = start.max(start.saturating_add(len).saturating_sub(1));
    headers.push(Header::new("Content-Length", &len.to_string()));

    SendPlan::File {
        status,
        headers,
        start,
        end,
        content_length: len,
        head_only: method == "HEAD",
    }
}

//! Byte-for-byte port of the response decision + headers produced by Express
//! 4.22.2 `res.sendFile(absPath)` / `res.download(absPath)`, i.e. of the
//! `send` 0.19.2 pipeline with `etag` 1.8.1, `fresh` 0.5.2, `range-parser`
//! 1.2.1, `mime` 1.6.0 and `content-disposition` 0.5.4.
//!
//! The module is std-only and self-contained so it can be copied verbatim into
//! `native/core/src/http_send.rs` of the `multicc_core` crate.
//!
//! # Contract
//!
//! [`plan`] assumes the caller already did what the Express route did before
//! handing the path to `send`:
//!
//! * the path is `path.resolve`d, absolute, and refers to an existing regular
//!   file (the route stat'ed it);
//! * no headers have been set on the response yet (Express may have set its own
//!   before the route ran; those are the caller's business).
//!
//! It then returns exactly what `send` would leave on `res`: the final status,
//! the ordered header list, and the byte range to stream.
//!
//! # Known deviations from V8
//!
//! [`parse_http_date`] reproduces `Date.parse` for: IMF-fixdate / RFC 1123
//! (`Sun, 06 Nov 1994 08:49:37 GMT`), RFC 850 (`Sunday, 06-Nov-94 08:49:37 GMT`),
//! asctime (`Sun Nov  6 08:49:37 1994`), and the ISO 8601 subset V8's ES5 date
//! parser accepts (whole-string match only, as V8 requires). It does **not**
//! reproduce the following V8 legacy behaviours:
//!
//! * timezone-less legacy forms are interpreted as **UTC**. V8 interprets them
//!   in the process local time zone, so `Date.parse("Sun Nov  6 08:49:37 1994")`
//!   differs by the local UTC offset (for a UTC process the two agree);
//! * non-`GMT`/`UT`/`UTC`/`Z` zone abbreviations (`EST`, `PDT`, ...), which V8
//!   maps through a fixed table;
//! * the random-access legacy grammar (e.g. `Jan 1, 2024`, `2024/01/01`,
//!   `01/01/2024`, weekday names other than a leading token).
//!
//! Within the supported grammar the legacy quirks are modelled exactly: the
//! 2-digit year rule is applied to the parsed *numeric value*, so V8's `094`
//! -> 1994 and `999` -> 999 both come out right; a leading weekday token is
//! skipped even when V8 does not recognise it; and day overflow rolls into the
//! next month (`2024-02-30` -> `2024-03-01`) just like `MakeDay`.
//!
//! [`mime_type`] lowercases with Unicode default case conversion, the same
//! algorithm as JS `toLowerCase` (spot-checked on U+0130, U+017F, U+1E9E and
//! U+212A); the extension table itself is ASCII-only.
//!
//! Everything else (mtime rounding, ETag, `toUTCString`, range parsing, fresh
//! checks, content-disposition quoting) is bit-exact against the real packages;
//! see the golden vectors under `tests/golden.rs`.

mod disposition;
mod etag;
mod http_date;
mod mime_table;
mod range_plan;
#[cfg(test)]
mod tests;

pub use self::disposition::attachment_disposition;
pub(crate) use self::etag::stat_date_ms;
pub use self::etag::{etag, node_mtime, FileStat};
pub use self::http_date::{parse_http_date, utc_string};
pub use self::mime_table::{content_type, mime_type, MIME_TYPES};
pub use self::range_plan::{plan, plan_with_preset, Header, SendPlan};

#[allow(unused_imports)]
use self::disposition::{
    has_hex_escape, is_separator, is_text, latin1_fallback, posix_basename, qstring,
    uri_component_unreserved, ustring,
};
#[allow(unused_imports)]
use self::etag::{js_math_round, js_number_to_hex, time_clip, MAX_TIME_MS};
#[allow(unused_imports)]
use self::http_date::{
    adjust_legacy_year, build_time, civil_from_days, days_from_civil, js_whitespace,
    month_from_name, parse_iso_8601, parse_legacy_date, read_digits, read_exact_digits,
    read_legacy_time, read_legacy_zone, skip_spaces, MONTHS, MS_PER_DAY, WEEKDAYS,
};
#[allow(unused_imports)]
use self::mime_table::{mime_extension, mime_lookup, DEFAULT_MIME};
#[allow(unused_imports)]
use self::range_plan::{
    already_set, current_value, has_no_cache, is_bytes_range, is_content_header_field, is_fresh,
    is_range_fresh, js_parse_int, parse_range, parse_token_list_fresh, parse_token_list_send,
    precondition_failure_with, truthy, ByteRange, ParsedRange,
};

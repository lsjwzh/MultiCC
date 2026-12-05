//! Correlated `opencode.log` error watchdog for OpenCode ACP turns.
//!
//! OpenCode CLI swallows upstream provider stream errors (capacity refusals
//! such as `[prefill_cap_refused] the cell is at capacity`, weekly/5-hour quota
//! exhaustion, auth/billing failures) into `~/.local/share/opencode/log/opencode.log`
//! while retrying silently with no stdout event, empty stderr, and no exit.
//!
//! This module performs a bounded, session/run-correlated tail scan of that log
//! file once a turn goes silent so `cli_runner::run_owned` can terminate the
//! wedged child cleanly and return `Outcome::Failed(error_text)` straight into
//! `ws_chat_native`'s classification and Auto failover pipeline.
use super::env::PreparedAccount;
use multicc_core::{
    api_contract,
    js::{JsString, JsValue as V},
};
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::OnceLock,
    time::Duration,
};

pub(super) const DEFAULT_MIN_SILENCE_MS: u64 = 10_000;
pub(super) const DEFAULT_POLL_MS: u64 = 5_000;
pub(super) const TAIL_BYTES: usize = 512 * 1024;
const CLOCK_SKEW_MS: f64 = 5_000.0;
const DIR_MATCH_PRE_MS: f64 = 10_000.0;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct CorrelatedError {
    pub timestamp_ms: f64,
    pub text: String,
    pub run: String,
    pub session_id: String,
}

pub(super) fn min_silence() -> Duration {
    let ms = std::env::var("MULTICC_OPENCODE_LOG_MIN_SILENCE_MS")
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_MIN_SILENCE_MS);
    Duration::from_millis(ms)
}

pub(super) fn poll_interval() -> Duration {
    let ms = std::env::var("MULTICC_OPENCODE_LOG_POLL_MS")
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .map(|v| v.max(25))
        .unwrap_or(DEFAULT_POLL_MS);
    Duration::from_millis(ms)
}

pub(super) fn resolve_log_path(
    account: &PreparedAccount,
    vendor_env: &[(String, String)],
    launch_home: &Path,
) -> PathBuf {
    if let Ok(override_path) = std::env::var("MULTICC_OPENCODE_LOG_PATH") {
        let trimmed = override_path.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    let xdg_data_home = account
        .set
        .iter()
        .rev()
        .chain(vendor_env.iter().rev())
        .find(|(k, v)| k == "XDG_DATA_HOME" && !v.trim().is_empty())
        .map(|(_, v)| PathBuf::from(v.trim()))
        .or_else(|| {
            std::env::var("XDG_DATA_HOME")
                .ok()
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        })
        .unwrap_or_else(|| launch_home.join(".local").join("share"));
    xdg_data_home
        .join("opencode")
        .join("log")
        .join("opencode.log")
}

pub(super) fn read_tail(path: &Path, max_bytes: usize) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    if len == 0 {
        return None;
    }
    let to_read = (len as usize).min(max_bytes);
    let truncated = len > max_bytes as u64;
    if truncated {
        file.seek(SeekFrom::Start(len - to_read as u64)).ok()?;
    }
    let mut buf = vec![0u8; to_read];
    let mut read_total = 0usize;
    while read_total < to_read {
        let n = file.read(&mut buf[read_total..]).ok()?;
        if n == 0 {
            break;
        }
        read_total += n;
    }
    buf.truncate(read_total);
    let text = String::from_utf8_lossy(&buf);
    if truncated {
        text.split_once('\n').map(|(_, rest)| rest.to_owned())
    } else {
        Some(text.into_owned())
    }
}

pub(super) fn check_correlated_error(
    log_path: &Path,
    native_session_id: Option<&str>,
    cwd: &Path,
    since_ms: f64,
    at_ms: f64,
) -> Option<CorrelatedError> {
    let tail = read_tail(log_path, TAIL_BYTES)?;
    let cwd_str = cwd.to_string_lossy();
    find_correlated_error(&tail, native_session_id, &cwd_str, since_ms, at_ms)
}

#[derive(Debug)]
struct ParsedLine {
    timestamp_ms: f64,
    level: String,
    run: String,
    session_id: String,
    directory: String,
    message: String,
}

fn unescape_quoted(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(next) = chars.next() {
                match next {
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    other => out.push(other),
                }
            } else {
                out.push('\\');
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn extract_field(line: &str, key: &str) -> String {
    let prefix_space = format!(" {key}=");
    let start = if let Some(rest) = line.strip_prefix(&format!("{key}=")) {
        rest
    } else if let Some(idx) = line.find(&prefix_space) {
        &line[idx + prefix_space.len()..]
    } else {
        return String::new();
    };
    if let Some(after_quote) = start.strip_prefix('"') {
        let bytes = after_quote.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'\\' {
                i += 2;
                continue;
            }
            if bytes[i] == b'"' {
                return unescape_quoted(&after_quote[..i]);
            }
            i += 1;
        }
        return unescape_quoted(after_quote);
    }
    start.split_whitespace().next().unwrap_or("").to_owned()
}

pub(super) fn extract_error_text(line: &str) -> String {
    let from_error_error = extract_field(line, "error.error");
    if !from_error_error.is_empty() {
        return from_error_error;
    }
    extract_field(line, "error.message")
}

fn parse_line(line: &str) -> Option<ParsedLine> {
    let rest = line.strip_prefix("timestamp=")?;
    let ts_raw = rest.split_whitespace().next()?;
    let timestamp_ms = chrono::DateTime::parse_from_rfc3339(ts_raw)
        .ok()?
        .timestamp_millis() as f64;
    Some(ParsedLine {
        timestamp_ms,
        level: extract_field(line, "level"),
        run: extract_field(line, "run"),
        session_id: extract_field(line, "session.id"),
        directory: extract_field(line, "directory"),
        message: extract_field(line, "message"),
    })
}

pub(super) fn find_correlated_error(
    tail: &str,
    native_session_id: Option<&str>,
    cwd: &str,
    since_ms: f64,
    at_ms: f64,
) -> Option<CorrelatedError> {
    let native_id = native_session_id.map(str::trim).filter(|s| !s.is_empty());
    let cwd_trimmed = cwd.trim();
    if native_id.is_none() && cwd_trimmed.is_empty() {
        return None;
    }
    let mut dir_runs: HashSet<String> = HashSet::new();
    let mut best: Option<CorrelatedError> = None;

    for raw in tail.lines() {
        let Some(entry) = parse_line(raw) else {
            continue;
        };
        if entry.timestamp_ms < since_ms - DIR_MATCH_PRE_MS.max(CLOCK_SKEW_MS)
            || entry.timestamp_ms > at_ms + CLOCK_SKEW_MS
        {
            continue;
        }
        if entry.level != "ERROR" {
            if !cwd_trimmed.is_empty()
                && entry.directory == cwd_trimmed
                && entry.timestamp_ms >= since_ms - DIR_MATCH_PRE_MS
                && matches!(
                    entry.message.as_str(),
                    "creating instance" | "fromDirectory"
                )
                && !entry.run.is_empty()
            {
                dir_runs.insert(entry.run);
            }
            continue;
        }
        if entry.timestamp_ms < since_ms - CLOCK_SKEW_MS {
            continue;
        }
        let text = {
            let extracted = extract_error_text(raw);
            if !extracted.is_empty() {
                extracted
            } else {
                entry.message.clone()
            }
        };
        if text.trim().is_empty() {
            continue;
        }
        let matches = match native_id {
            Some(sid) => {
                if !entry.session_id.is_empty() {
                    entry.session_id == sid
                } else {
                    !entry.run.is_empty() && dir_runs.contains(&entry.run)
                }
            }
            None => !entry.run.is_empty() && dir_runs.contains(&entry.run),
        };
        if !matches {
            continue;
        }
        if best
            .as_ref()
            .is_none_or(|prev| entry.timestamp_ms >= prev.timestamp_ms)
        {
            best = Some(CorrelatedError {
                timestamp_ms: entry.timestamp_ms,
                text,
                run: entry.run,
                session_id: entry.session_id,
            });
        }
    }
    best
}

/// Preserve safe action URLs (such as OpenCode workspace billing links) while
/// sanitizing secrets/tokens through `api_contract::sanitize`.
pub(crate) fn sanitize_with_urls(raw: &str) -> String {
    static URL_RE: OnceLock<Regex> = OnceLock::new();
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let re = URL_RE.get_or_init(|| Regex::new(r#"https?://[^\s"']+"#).expect("valid url regex"));
    let mut urls: Vec<String> = Vec::new();
    let mut masked = String::with_capacity(trimmed.len());
    let mut last = 0usize;
    for m in re.find_iter(trimmed) {
        masked.push_str(&trimmed[last..m.start()]);
        let idx = urls.len();
        urls.push(m.as_str().to_owned());
        masked.push_str(&format!("\u{0000}URL{idx}\u{0000}"));
        last = m.end();
    }
    masked.push_str(&trimmed[last..]);

    let mut sanitized =
        api_contract::sanitize(&V::from(masked.as_str()), &JsString::from("")).to_string_lossy();
    for (idx, url) in urls.iter().enumerate() {
        sanitized = sanitized.replace(&format!("\u{0000}URL{idx}\u{0000}"), url);
    }
    sanitized.trim().to_owned()
}

pub(crate) fn parse_reset_delay_ms(text: &str) -> Option<u64> {
    static RESETS_IN_RE: OnceLock<Regex> = OnceLock::new();
    static UNIT_RE: OnceLock<Regex> = OnceLock::new();
    let resets_re = RESETS_IN_RE
        .get_or_init(|| Regex::new(r"(?i)resets?\s+in\s+([^.;\n]+)").expect("resets regex"));
    let unit_re = UNIT_RE.get_or_init(|| {
        Regex::new(
            r"(?i)(\d+(?:\.\d+)?)\s*(d|day|days|h|hr|hrs|hour|hours|m|min|mins|minute|minutes)\b",
        )
        .expect("unit regex")
    });
    let clause = resets_re.captures(text)?.get(1)?.as_str();
    let mut total_ms = 0.0f64;
    for cap in unit_re.captures_iter(clause) {
        let Ok(value) = cap[1].parse::<f64>() else {
            continue;
        };
        if !value.is_finite() || value < 0.0 {
            continue;
        }
        let unit = cap[2].to_ascii_lowercase();
        if unit == "d" || unit.starts_with("day") {
            total_ms += value * 86_400_000.0;
        } else if unit == "h" || unit.starts_with("hr") || unit.starts_with("hour") {
            total_ms += value * 3_600_000.0;
        } else {
            total_ms += value * 60_000.0;
        }
    }
    if total_ms > 0.0 {
        Some(total_ms.round() as u64)
    } else {
        None
    }
}

pub(crate) fn rate_limit_info_from_error(message: &str, now_ms: f64) -> Option<Value> {
    static WEEKLY_RE: OnceLock<Regex> = OnceLock::new();
    static FIVE_HOUR_RE: OnceLock<Regex> = OnceLock::new();
    let weekly = WEEKLY_RE
        .get_or_init(|| Regex::new(r"(?i)\bweekly\s+usage\s+limit\s+reached\b").expect("weekly"));
    let five_hour = FIVE_HOUR_RE.get_or_init(|| {
        Regex::new(r"(?i)\b(?:5\s*h(?:our)?|five[-\s]?hour|rolling)\s+usage\s+limit\s+reached\b")
            .expect("five_hour")
    });
    let rate_limit_type = if weekly.is_match(message) {
        "weekly"
    } else if five_hour.is_match(message) {
        "five_hour"
    } else {
        return None;
    };
    let resets_at = parse_reset_delay_ms(message)
        .map(|delay_ms| ((now_ms + delay_ms as f64) / 1000.0).trunc() as i64);
    Some(json!({
        "rateLimitType": rate_limit_type,
        "status": "rejected",
        "utilization": 1,
        "resetsAt": resets_at,
        "provider": "opencode",
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CAPACITY_ERR: &str = "AI_APICallError: Upstream request failed: [prefill_cap_refused] the cell is at capacity; retry shortly (after 5 s)";
    const QUOTA_ERR: &str = "AI_APICallError: Weekly usage limit reached. Resets in 2 days. To continue using this model now, enable usage from your available balance: https://opencode.ai/workspace/wrk_01KWCDPN4GC6QA5325NCTC1AE9/go";

    fn ts_ms(iso: &str) -> f64 {
        chrono::DateTime::parse_from_rfc3339(iso)
            .unwrap()
            .timestamp_millis() as f64
    }

    #[test]
    fn correlates_capacity_error_by_native_session_id() {
        let since = ts_ms("2026-12-05T14:00:00.000Z");
        let at = ts_ms("2026-12-05T14:00:15.000Z");
        let tail = format!(
            "timestamp=2026-12-05T14:00:04.000Z level=ERROR run=r1 session.id=ses_other message=\"stream error\" error.error=\"other error\"\n\
             timestamp=2026-12-05T14:00:05.000Z level=ERROR run=r2 session.id=ses_mine message=\"stream error\" error.error=\"{CAPACITY_ERR}\"\n"
        );
        let hit = find_correlated_error(&tail, Some("ses_mine"), "/work/a", since, at)
            .expect("correlated capacity error");
        assert_eq!(hit.session_id, "ses_mine");
        assert_eq!(hit.text, CAPACITY_ERR);
    }

    #[test]
    fn correlates_first_turn_error_by_cwd_and_run_id_without_cross_session_leak() {
        let since = ts_ms("2026-12-05T14:00:00.000Z");
        let at = ts_ms("2026-12-05T14:00:15.000Z");
        let tail = format!(
            "timestamp=2026-12-05T14:00:00.500Z level=INFO run=run_mine message=\"creating instance\" directory=\"/work/my dir\"\n\
             timestamp=2026-12-05T14:00:00.600Z level=INFO run=run_other message=\"creating instance\" directory=/work/other\n\
             timestamp=2026-12-05T14:00:03.000Z level=ERROR run=run_other message=\"stream error\" error.error=\"wrong session\"\n\
             timestamp=2026-12-05T14:00:04.000Z level=ERROR run=run_mine message=\"stream error\" error.error=\"{CAPACITY_ERR}\"\n"
        );
        let hit = find_correlated_error(&tail, None, "/work/my dir", since, at)
            .expect("first-turn cwd correlation");
        assert_eq!(hit.run, "run_mine");
        assert_eq!(hit.text, CAPACITY_ERR);

        // Other session's error must not match when our run has no ERROR line.
        let other_only = "timestamp=2026-12-05T14:00:00.500Z level=INFO run=run_mine message=\"creating instance\" directory=/work/a\n\
             timestamp=2026-12-05T14:00:00.600Z level=INFO run=run_other message=\"creating instance\" directory=/work/b\n\
             timestamp=2026-12-05T14:00:03.000Z level=ERROR run=run_other message=\"stream error\" error.error=\"wrong\"\n";
        assert!(find_correlated_error(other_only, None, "/work/a", since, at).is_none());
    }

    #[test]
    fn ignores_errors_from_prior_turns_before_window() {
        let since = ts_ms("2026-12-05T14:00:00.000Z");
        let at = ts_ms("2026-12-05T14:00:15.000Z");
        let tail = format!(
            "timestamp=2026-12-05T13:58:00.000Z level=ERROR run=r1 session.id=ses_mine message=\"stream error\" error.error=\"{CAPACITY_ERR}\"\n"
        );
        assert!(find_correlated_error(&tail, Some("ses_mine"), "/work/a", since, at).is_none());
    }

    #[test]
    fn preserves_action_urls_and_parses_quota_limit_info() {
        let sanitized = sanitize_with_urls(QUOTA_ERR);
        assert!(sanitized.contains("Weekly usage limit reached"));
        assert!(
            sanitized.contains("https://opencode.ai/workspace/wrk_01KWCDPN4GC6QA5325NCTC1AE9/go")
        );

        let now = ts_ms("2026-12-05T14:00:00.000Z");
        let info = rate_limit_info_from_error(QUOTA_ERR, now).expect("weekly limit info");
        assert_eq!(info["rateLimitType"], "weekly");
        assert_eq!(info["provider"], "opencode");
        assert_eq!(info["utilization"], 1);
        assert_eq!(
            info["resetsAt"],
            ((now + 2.0 * 86_400_000.0) / 1000.0).trunc() as i64
        );
    }

    #[test]
    fn read_tail_drops_partial_leading_line_when_truncated() {
        let dir = std::env::temp_dir().join(format!(
            "multicc-oc-tail-{}",
            multicc_core::random_id::random_uuid_v4().unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("opencode.log");
        let content = format!(
            "first-long-line-that-will-be-cut-in-half\n{}\n",
            "timestamp=2026-12-05T14:00:05.000Z level=ERROR run=r1 session.id=s1 error.error=\"boom\""
        );
        std::fs::write(&file, &content).unwrap();
        let tail = read_tail(&file, 100).expect("tail");
        assert!(tail.starts_with("timestamp=2026-12-05"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

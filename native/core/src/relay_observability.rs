//! Borrowed-CLI (借道) relay observability: a dedicated append-only JSONL log
//! for relay turns, their dial timings, and the tunnel reachability probe.
//!
//! These records do not go to stdout. The gateway's stdout and stderr are the
//! copy-truncated `multicc.log` / `multicc-error.log`, held to a 5 MB tail by
//! default, which a busy host churns through in hours; these records exist to
//! answer "which hop failed at 07:12 three days ago". They get their own file
//! per UTC day instead, which nothing else writes to:
//!
//!   `<data_root>/logs/relay-YYYY-MM-DD.jsonl`
//!
//! The gateway installs the directory once at boot through [`init`]; until
//! then every record is dropped, and nothing here ever fails a turn. Each
//! process appends straight into the file for the record's own date, so two
//! gateways sharing a data root never race over a rename. Retention sits with
//! the rest of log retention: `maintenance::run_log_housekeeping_once` calls
//! [`prune_old_daily_files`]. `log_housekeeping::sweep` leaves these files
//! alone, because it only recognises `*.log` names.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{Datelike, NaiveDate};
use serde_json::{json, Map, Value};

/// Prefix of a daily relay log's name.
pub const FILE_PREFIX: &str = "relay-";
/// Suffix of a daily relay log's name.
pub const FILE_SUFFIX: &str = ".jsonl";
/// A daily relay log is deleted once its date is more than this many days old.
pub const DEFAULT_RETAIN_DAYS: u64 = 7;
/// The probe writes a few hundred bytes per host per 30s, so a day's file is
/// megabytes at most; the cap only bounds a bug that logs far more than that.
const MAX_DAILY_BYTES: u64 = 64 * 1024 * 1024;

static SINK: OnceLock<PathBuf> = OnceLock::new();
/// The date whose capped marker has been written, so the cap is announced
/// once per day rather than per dropped record.
static CAP_MARKED: Mutex<Option<String>> = Mutex::new(None);

/// Append relay records to `<logs_dir>/relay-YYYY-MM-DD.jsonl`. First call wins.
pub fn init(logs_dir: &Path) {
    let _ = fs::create_dir_all(logs_dir);
    let _ = SINK.set(logs_dir.to_path_buf());
}

/// The file holding a UTC date's relay records.
pub fn daily_path(logs_dir: &Path, utc_date: &str) -> PathBuf {
    logs_dir.join(format!("{FILE_PREFIX}{utc_date}{FILE_SUFFIX}"))
}

/// Append one structured record to today's file.
///
/// Observability never fails a turn: an unwritable sink is dropped silently.
/// The write is deliberately not fsynced — a relay turn must not pay for a
/// disk flush at every bracket.
pub fn log(event: &str, fields: &[(&str, Value)]) {
    let Some(logs_dir) = SINK.get() else {
        return;
    };
    let ts = now_iso();
    let (Some(date), Some(line)) = (
        ts.get(..10).filter(|d| parse_iso_date(d).is_some()),
        encode_record(&ts, event, fields),
    ) else {
        return;
    };
    let path = daily_path(logs_dir, date);
    match append(&path, &line) {
        Ok(true) => {}
        Ok(false) => {
            // Past the cap the day's records stop, but not without saying so.
            let mut marked = cap_marked();
            if marked.as_deref() == Some(date) {
                return;
            }
            let Some(marker) = encode_record(
                &ts,
                "relay_log_capped",
                &[("date", json!(date)), ("maxBytes", json!(MAX_DAILY_BYTES))],
            ) else {
                return;
            };
            *marked = Some(date.to_owned());
            drop(marked);
            if let Ok(mut file) = open_append(&path) {
                let _ = append_uncapped(&mut file, &marker);
            }
        }
        Err(_) => {}
    }
}

fn cap_marked() -> std::sync::MutexGuard<'static, Option<String>> {
    CAP_MARKED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn encode_record(ts: &str, event: &str, fields: &[(&str, Value)]) -> Option<Vec<u8>> {
    // Same leading keys as the gateway's `log_line`, in the same order.
    let mut record = Map::new();
    record.insert("ts".into(), Value::String(ts.to_owned()));
    record.insert("service".into(), Value::String("multicc".into()));
    record.insert("event".into(), Value::String(event.to_owned()));
    for (key, value) in fields {
        record.insert((*key).into(), value.clone());
    }
    let mut line = serde_json::to_vec(&Value::Object(record)).ok()?;
    line.push(b'\n');
    Some(line)
}

/// `Ok(true)` when written, `Ok(false)` when the day's file is over the cap.
fn append(path: &Path, line: &[u8]) -> io::Result<bool> {
    let mut file = open_append(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    if meta.len() > MAX_DAILY_BYTES {
        return Ok(false);
    }
    append_uncapped(&mut file, line)?;
    Ok(true)
}

fn append_uncapped(file: &mut File, line: &[u8]) -> io::Result<()> {
    // One O_APPEND write, so concurrent writers in this or another process
    // sharing the directory never interleave inside a line and no lock is
    // taken on the hot path.
    file.write_all(line)
}

fn open_append(path: &Path) -> io::Result<File> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Records carry session ids and host names; and a planted symlink at
        // this path would append them somewhere else.
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(not(unix))]
    {
        if fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink()) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
    }
    options.open(path)
}

/// Delete the daily relay logs in `logs_dir` whose date is more than
/// `retain_days` before `now_ms`, and return them as `name(<age>d,<bytes>B)`
/// in the shape `log_housekeeping::sweep` reports for deleted logs.
///
/// Only regular files named exactly `relay-YYYY-MM-DD.jsonl` are considered;
/// a future-dated file is kept until its date has actually passed.
pub fn prune_old_daily_files(logs_dir: &Path, now_ms: f64, retain_days: u64) -> Vec<String> {
    let Some(today) = crate::js::date_to_iso_string(now_ms)
        .and_then(|iso| iso.get(..10).and_then(parse_iso_date))
    else {
        return Vec::new();
    };
    let Ok(entries) = fs::read_dir(logs_dir) else {
        return Vec::new();
    };
    let mut removed = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(file_date) = parse_daily_filename(&name) else {
            continue;
        };
        let age_days = today.num_days_from_ce() as i64 - file_date.num_days_from_ce() as i64;
        if age_days <= retain_days as i64 {
            continue;
        }
        // `entry.file_type()` does not follow links: a symlink wearing the
        // daily name is not ours to remove.
        if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
            continue;
        }
        let bytes = fs::symlink_metadata(entry.path())
            .map(|meta| meta.len())
            .unwrap_or(0);
        if fs::remove_file(entry.path()).is_ok() {
            removed.push(format!("{name}({age_days}d,{bytes}B)"));
        }
    }
    removed.sort();
    removed
}

fn parse_iso_date(date: &str) -> Option<NaiveDate> {
    if date.len() != 10 {
        return None;
    }
    NaiveDate::parse_from_str(date, "%Y-%m-%d").ok()
}

fn parse_daily_filename(name: &str) -> Option<NaiveDate> {
    let date = name.strip_prefix(FILE_PREFIX)?.strip_suffix(FILE_SUFFIX)?;
    parse_iso_date(date)
}

/// Whether a socket's endpoints fall in Clash / mihomo's default fake-ip range
/// (`198.18.0.0/15`), reported as `"tun"`, or `"direct"` otherwise.
///
/// Under a TUN proxy the TCP handshake is answered by the local stack within
/// milliseconds while the proxy dials the real destination on its own, so a
/// dead tunnel surfaces during the TLS handshake rather than at `connect`.
/// Recording this keeps a TLS-phase failure on a `tun` socket from being read
/// as a certificate problem, and says that `tcpMs` measured only the local hop.
pub fn via_label(local: Option<SocketAddr>, peer: Option<SocketAddr>) -> &'static str {
    let in_fake_ip_range = |addr: SocketAddr| match addr.ip() {
        IpAddr::V4(ip) => ip.octets()[..2] == [198, 18] || ip.octets()[..2] == [198, 19],
        IpAddr::V6(ip) => ip
            .to_ipv4_mapped()
            .is_some_and(|v4| v4.octets()[..2] == [198, 18] || v4.octets()[..2] == [198, 19]),
    };
    if local.is_some_and(in_fake_ip_range) || peer.is_some_and(in_fake_ip_range) {
        "tun"
    } else {
        "direct"
    }
}

fn now_iso() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as f64)
        .unwrap_or(0.0);
    crate::js::date_to_iso_string(millis).unwrap_or_default()
}

/// Round to the 3 decimals the gateway's `http_request` durations use.
pub fn round_ms(value: f64) -> Value {
    let rounded = (value * 1000.0).round() / 1000.0;
    serde_json::Number::from_f64(rounded)
        .map(Value::Number)
        .unwrap_or(Value::Null)
}

/// A stable, non-reversible label for a relay share token, so a record can
/// tell two shares apart without ever carrying the credential itself. Matches
/// the 12 hex characters `relay_shares` already exposes as `tokenFingerprint`.
pub fn share_fingerprint(token: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(token.as_bytes())
        .iter()
        .take(6)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// `host:port` for a relay URL, the key every relay record is grouped by.
pub fn host_label(url: &url::Url) -> String {
    let host = url.host_str().unwrap_or("");
    match url.port_or_known_default() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "multicc-relay-obs-{tag}-{}-{nanos}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn utc_ms(rfc3339: &str) -> f64 {
        chrono::DateTime::parse_from_rfc3339(rfc3339)
            .unwrap()
            .timestamp_millis() as f64
    }

    #[test]
    fn record_starts_with_the_timestamp_and_is_one_json_line() {
        let line = encode_record(
            "2026-12-13T07:12:22.001Z",
            "relay_dial",
            &[
                ("host", json!("ai.r725091.nyat.app:21169")),
                ("ok", json!(false)),
            ],
        )
        .unwrap();
        let text = String::from_utf8(line).unwrap();
        assert!(
            text.starts_with(
                "{\"ts\":\"2026-12-13T07:12:22.001Z\",\"service\":\"multicc\",\"event\":\"relay_dial\","
            ),
            "{text}"
        );
        assert!(text.ends_with("}\n"));
        assert_eq!(text.matches('\n').count(), 1);
    }

    #[test]
    fn append_writes_and_appends_to_the_dated_file() {
        let dir = temp_dir("append");
        let path = daily_path(&dir, "2026-12-13");
        assert!(append(&path, b"{\"ts\":\"2026-12-13T07:12:22.001Z\"}\n").unwrap());
        assert!(append(&path, b"{\"ts\":\"2026-12-13T07:12:23.001Z\"}\n").unwrap());
        let body = fs::read_to_string(&path).unwrap();
        assert_eq!(body.lines().count(), 2);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn append_refuses_to_follow_a_symlink() {
        let dir = temp_dir("symlink");
        let elsewhere = dir.join("elsewhere.txt");
        let link = daily_path(&dir, "2026-12-13");
        fs::write(&elsewhere, "untouched\n").unwrap();
        std::os::unix::fs::symlink(&elsewhere, &link).unwrap();
        assert!(append(&link, b"record\n").is_err());
        assert_eq!(fs::read_to_string(&elsewhere).unwrap(), "untouched\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn prune_deletes_only_daily_files_past_retention() {
        let dir = temp_dir("prune");
        let write = |date: &str| fs::write(daily_path(&dir, date), "{}\n").unwrap();
        write("2026-12-13");
        write("2026-12-06"); // exactly 7 days old: kept
        write("2026-12-05"); // 8 days old: deleted
        let unrelated = dir.join("secret-audit.jsonl");
        fs::write(&unrelated, "{}\n").unwrap();
        let malformed = dir.join("relay-note.jsonl");
        fs::write(&malformed, "{}\n").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&unrelated, daily_path(&dir, "2020-01-01")).unwrap();

        let now_ms = utc_ms("2026-12-13T12:00:00Z");
        let removed = prune_old_daily_files(&dir, now_ms, DEFAULT_RETAIN_DAYS);
        assert_eq!(removed, vec!["relay-2026-12-05.jsonl(8d,3B)".to_string()]);
        assert!(!daily_path(&dir, "2026-12-05").exists());
        assert!(daily_path(&dir, "2026-12-06").exists());
        assert!(daily_path(&dir, "2026-12-13").exists());
        assert!(unrelated.exists());
        assert!(malformed.exists());
        #[cfg(unix)]
        assert!(fs::symlink_metadata(daily_path(&dir, "2020-01-01")).is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn prune_keeps_a_future_dated_file() {
        let dir = temp_dir("future");
        let write = |date: &str| fs::write(daily_path(&dir, date), "{}\n").unwrap();
        write("2026-12-13");
        write("2027-01-01");
        let now_ms = utc_ms("2026-12-13T12:00:00Z");
        assert!(prune_old_daily_files(&dir, now_ms, DEFAULT_RETAIN_DAYS).is_empty());
        assert!(daily_path(&dir, "2027-01-01").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn via_label_recognises_the_clash_tun_range_on_either_endpoint() {
        let tun = Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 18, 0, 1)), 1));
        let tun_peer = Some(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(198, 19, 255, 1)),
            1,
        ));
        let lan = Some(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10)),
            1,
        ));
        let loopback = Some(SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 1));
        assert_eq!(via_label(tun, lan), "tun");
        assert_eq!(via_label(lan, tun_peer), "tun");
        assert_eq!(via_label(lan, loopback), "direct");
        assert_eq!(via_label(None, None), "direct");
    }

    #[test]
    fn fingerprint_is_twelve_hex_and_hides_the_token() {
        let fingerprint = share_fingerprint("mcr1.jBDuHoc9cIBv3yKw.relay_secret");
        assert_eq!(fingerprint.len(), 12);
        assert!(fingerprint.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(share_fingerprint("other"), fingerprint);
    }

    #[test]
    fn host_label_keeps_the_implied_port() {
        let https = url::Url::parse("https://ai.r725091.nyat.app:21169/agy-proxy/x").unwrap();
        assert_eq!(host_label(&https), "ai.r725091.nyat.app:21169");
        let implied = url::Url::parse("wss://example.test/turn").unwrap();
        assert_eq!(host_label(&implied), "example.test:443");
    }

    #[test]
    fn round_ms_matches_http_request_precision() {
        assert_eq!(round_ms(1.23456), json!(1.235));
        assert_eq!(round_ms(f64::NAN), Value::Null);
    }
}

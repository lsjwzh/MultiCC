//! Offline compaction for JSONL transcripts: age-based projection, per-row
//! limits, byte trimming, aux ring buffer, manifests and blob GC.
//!
//! Everything here is idempotent and interruptible: the replacement is written
//! to a sibling temp file, fsynced and renamed, so a crash leaves either the
//! old or the new file. Callers that need a rollback copy pass a backup dir
//! first ([`backup_file`]); the module itself never deletes the only copy.
//!
//! The maintenance path deliberately keeps the single-file layout readers
//! already understand. `sessions/<id>/manifest.json` records the logical
//! segment (row range, byte totals, first/last timestamps) and the policy that
//! produced it, so byte trimming is observable without changing the read
//! protocol.

use crate::chat_history_blob;
use crate::chat_history_file::{safe_stem, transcript_path, visit_transcript};
use crate::chat_history_index_db as index_db;
use crate::js::{json_parse, json_stringify, json_stringify_or_undefined, JsString, JsValue};
use serde::Serialize;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const AUX_SESSION: &str = "__aux__";
pub const DEFAULT_AUX_KEEP: usize = 200;
pub const DEFAULT_KEEP_RECENT_ROWS: usize = 200;
pub const DEFAULT_MAX_SESSION_BYTES: u64 = 64 * 1024 * 1024;
pub const DEFAULT_AUX_RUN_TTL: Duration = Duration::from_secs(14 * 24 * 60 * 60);
/// Per-row content cap for the aux ring. Aux is a UI journal; live rows can be
/// ~18 KB each, so without a cap 200 rows alone exceed the 2 MB target.
pub const AUX_CONTENT_MAX_BYTES: usize = 8 * 1024;

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

#[derive(Clone, Debug)]
pub struct Options {
    pub now_ms: i64,
    pub warm_after_days: u64,
    pub cold_after_days: u64,
    pub aux_keep: usize,
    pub max_session_bytes: u64,
    pub keep_recent_rows: usize,
    /// New `$blob` references require the new reader. Migrations against a
    /// still-running legacy addon keep this false.
    pub externalize: bool,
    pub backup_dir: Option<PathBuf>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            now_ms: now_millis(),
            warm_after_days: 7,
            cold_after_days: 30,
            aux_keep: DEFAULT_AUX_KEEP,
            max_session_bytes: DEFAULT_MAX_SESSION_BYTES,
            keep_recent_rows: DEFAULT_KEEP_RECENT_ROWS,
            externalize: false,
            backup_dir: None,
        }
    }
}

pub fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct SessionReport {
    pub session: String,
    pub before_bytes: u64,
    pub after_bytes: u64,
    pub rows_before: usize,
    pub rows_after: usize,
    pub aged_warm: usize,
    pub aged_cold: usize,
    pub trimmed: usize,
    pub truncated: usize,
    pub externalized: usize,
    pub skipped: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct RunReport {
    pub sessions: Vec<SessionReport>,
    pub aux: Option<SessionReport>,
    pub blobs: Option<BlobReport>,
    pub aux_runs_removed: usize,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct BlobReport {
    pub scanned: usize,
    pub referenced: usize,
    pub removed: usize,
    pub failed: usize,
}

fn file_stem(path: &Path) -> String {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Copies a transcript aside before it is rewritten. Returns the backup path.
pub fn backup_file(path: &Path, dir: &Path) -> io::Result<PathBuf> {
    fs::create_dir_all(dir)?;
    let stamp = now_millis();
    let name = format!("{}.{stamp}.bak", file_stem(path));
    let target = dir.join(name);
    fs::copy(path, &target)?;
    Ok(target)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let temp = path.with_extension(format!("json.tmp.{}", std::process::id()));
    {
        let mut options = OpenOptions::new();
        options.create(true).truncate(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    fs::rename(&temp, path)?;
    if let Some(parent) = path.parent() {
        if let Ok(dir) = File::open(parent) {
            let _ = dir.sync_all();
        }
    }
    Ok(())
}

/// Reads every JSON object row along with the raw file bytes so callers can
/// skip rewriting transcripts whose serialized output is byte-identical.
fn read_rows_with_raw(path: &Path) -> io::Result<(Vec<JsValue>, Vec<u8>)> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok((Vec::new(), Vec::new()))
        }
        Err(error) => return Err(error),
    };
    let mut reader = BufReader::new(file);
    let mut rows = Vec::new();
    let mut raw = Vec::new();
    let mut line = Vec::new();
    let mut first = true;
    loop {
        line.clear();
        let count = reader.read_until(b'\n', &mut line)?;
        if count == 0 {
            break;
        }
        raw.extend_from_slice(&line);
        let complete = line.last() == Some(&b'\n');
        if complete {
            line.pop();
        }
        let text = String::from_utf8_lossy(&line);
        let text = if first {
            first = false;
            text.strip_prefix('\u{feff}').unwrap_or(&text)
        } else {
            &text
        };
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }
        match json_parse(trimmed) {
            Ok(value) => rows.push(value),
            Err(_) if !complete && !rows.is_empty() => break,
            Err(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "chat history row is not valid JSON",
                ))
            }
        }
    }
    Ok((rows, raw))
}

/// Reads every JSON object row. Torn last lines after at least one valid row
/// are ignored, mirroring the read path.
#[cfg(test)]
fn read_rows(path: &Path) -> io::Result<Vec<JsValue>> {
    read_rows_with_raw(path).map(|(rows, _)| rows)
}

fn row_timestamp(value: &JsValue) -> Option<i64> {
    match value.get("ts") {
        Some(JsValue::Number(number)) if number.is_finite() && *number > 0.0 => {
            Some(*number as i64)
        }
        Some(JsValue::String(text)) => text.to_string_lossy().trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn object_entries(value: &JsValue) -> Option<&Vec<(JsString, JsValue)>> {
    match value {
        JsValue::Object(entries) => Some(entries),
        _ => None,
    }
}

fn take(value: &JsValue, key: &str) -> Option<JsValue> {
    object_entries(value)?
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.clone())
}

fn tools_summary(tools: &JsValue) -> Option<JsValue> {
    let JsValue::Array(items) = tools else {
        return None;
    };
    let mut order: Vec<(String, u64)> = Vec::new();
    for item in items {
        let name = match item.get("name") {
            Some(JsValue::String(name)) => name.to_string_lossy(),
            _ => continue,
        };
        if let Some(entry) = order.iter_mut().find(|(candidate, _)| *candidate == name) {
            entry.1 += 1;
        } else {
            order.push((name, 1));
        }
    }
    if order.is_empty() {
        return Some(JsValue::Array(Vec::new()));
    }
    Some(JsValue::Array(
        order
            .into_iter()
            .map(|(name, count)| {
                JsValue::object(vec![
                    ("name", JsValue::string(&name)),
                    ("count", JsValue::Number(count as f64)),
                ])
            })
            .collect(),
    ))
}

/// Aux rows are a UI journal, not replayable history. Keeping only the fields
/// the aux panel renders keeps the 200-row ring near 1 MB even when individual
/// prompts/answers are long.
pub(crate) fn compact_aux_row(value: &JsValue) -> JsValue {
    let mut entries = Vec::new();
    let mut truncated = matches!(value.get("truncated"), Some(JsValue::Bool(true)))
        || value.get("tools").is_some()
        || value.get("contextTrace").is_some();
    for key in [
        "id",
        "role",
        "content",
        "ts",
        "taskId",
        "taskType",
        "error",
        "durationMs",
        "cancelled",
        "queueMs",
        "startedAt",
        "enqueuedAt",
    ] {
        if let Some(mut field) = take(value, key) {
            if key == "content" {
                if let JsValue::String(text) = &field {
                    let raw = text.to_string_lossy();
                    if raw.len() > AUX_CONTENT_MAX_BYTES {
                        let mut end = AUX_CONTENT_MAX_BYTES;
                        while end > 0 && !raw.is_char_boundary(end) {
                            end -= 1;
                        }
                        let mut kept = raw[..end].to_string();
                        kept.push('…');
                        truncated = true;
                        field = JsValue::String(JsString::from_rust_str(&kept));
                    }
                }
            }
            entries.push((JsString::from(key), field));
        }
    }
    if truncated {
        entries.push((JsString::from("truncated"), JsValue::Bool(true)));
    }
    JsValue::Object(entries)
}

fn archived_tools(value: &JsValue) -> usize {
    match value.get("tools") {
        Some(JsValue::Array(items)) => items.len(),
        _ => 0,
    }
}

/// Warm projection: drop heavy fields, keep replay/attribution essentials.
fn warm_row(value: &JsValue) -> JsValue {
    let mut entries = Vec::new();
    for key in [
        "role",
        "content",
        "ts",
        "id",
        "turnId",
        "taskId",
        "taskName",
        "taskShortCode",
        "auxRunId",
        "usage",
        "_interim",
        "deliveryId",
        "clientMsgId",
    ] {
        if let Some(field) = take(value, key) {
            entries.push((JsString::from(key), field));
        }
    }
    if let Some(tools) = value.get("tools").and_then(tools_summary) {
        entries.push((JsString::from("tools"), tools));
    }
    entries.push((JsString::from("aged"), JsValue::string("warm")));
    JsValue::Object(entries)
}

/// Cold projection: content only, plus the replay-required identity fields.
fn cold_row(value: &JsValue) -> JsValue {
    let role = take(value, "role");
    let assistant_or_user = matches!(
        role.as_ref(),
        Some(JsValue::String(role)) if role == "assistant" || role == "user"
    );
    let mut entries = Vec::new();
    if let Some(role) = role {
        entries.push((JsString::from("role"), role));
    }
    if let Some(id) = take(value, "id") {
        entries.push((JsString::from("id"), id));
    }
    if let Some(turn) = take(value, "turnId") {
        entries.push((JsString::from("turnId"), turn));
    }
    if let Some(ts) = take(value, "ts") {
        entries.push((JsString::from("ts"), ts));
    }
    let archived = archived_tools(value);
    if assistant_or_user {
        if let Some(content) = take(value, "content") {
            let empty = matches!(&content, JsValue::String(text) if text.to_string_lossy().trim().is_empty());
            if !empty {
                entries.push((JsString::from("content"), content));
            }
        }
    }
    entries.push((JsString::from("aged"), JsValue::string("cold")));
    if archived > 0 {
        entries.push((
            JsString::from("archivedTools"),
            JsValue::Number(archived as f64),
        ));
    }
    JsValue::Object(entries)
}

fn age_days(value: &JsValue, now_ms: i64, warm_days: u64, cold_days: u64) -> Option<u8> {
    let ts = row_timestamp(value)?;
    let age = now_ms.saturating_sub(ts);
    if age >= (cold_days as i64).saturating_mul(DAY_MS) {
        Some(2)
    } else if age >= (warm_days as i64).saturating_mul(DAY_MS) {
        Some(1)
    } else {
        Some(0)
    }
}

fn prepare_line(
    root: &Path,
    value: &mut JsValue,
    opts: &Options,
    report: &mut SessionReport,
) -> (Vec<u8>, u64) {
    match age_days(
        value,
        opts.now_ms,
        opts.warm_after_days,
        opts.cold_after_days,
    ) {
        Some(1) => {
            *value = warm_row(value);
            report.aged_warm += 1;
        }
        Some(2) => {
            *value = cold_row(value);
            report.aged_cold += 1;
        }
        _ => {}
    }
    let (logical, truncated) = chat_history_blob::prepare_row_with(root, value, opts.externalize);
    if truncated {
        report.truncated += 1;
    }
    if opts.externalize && logical > json_stringify(value).map_or(0, |text| text.len()) as u64 {
        report.externalized += 1;
    }
    let mut line = json_stringify_or_undefined(value).into_bytes();
    line.push(b'\n');
    (line, logical)
}

fn manifest_path(root: &Path, session: &str) -> PathBuf {
    root.join("sessions")
        .join(safe_stem(session.encode_utf16()))
        .join("manifest.json")
}

#[allow(clippy::too_many_arguments)]
fn write_manifest(
    root: &Path,
    session: &str,
    file: &Path,
    rows: usize,
    bytes: u64,
    first_ts: Option<i64>,
    last_ts: Option<i64>,
    opts: &Options,
) -> io::Result<()> {
    let path = manifest_path(root, session);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let manifest = serde_json::json!({
        "version": 1,
        "sessionId": session,
        "segments": [{
            "path": file.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default(),
            "rows": rows,
            "bytes": bytes,
            "firstTs": first_ts,
            "lastTs": last_ts,
        }],
        "policy": {
            "warmAfterDays": opts.warm_after_days,
            "coldAfterDays": opts.cold_after_days,
            "maxSessionBytes": opts.max_session_bytes,
            "keepRecentRows": opts.keep_recent_rows,
            "externalized": opts.externalize,
        },
        "updatedAt": opts.now_ms,
        "rows": rows,
        "bytes": bytes,
        "firstTs": first_ts,
        "lastTs": last_ts,
    });
    let body = serde_json::to_vec_pretty(&manifest).map_err(io::Error::other)?;
    write_atomic(&path, &body)
}

/// Rewrites one session, applying aging + limits + byte trimming. `aux` keeps
/// only the newest `aux_keep` rows and never participates in the byte index.
pub fn maintain_session(root: &Path, session: &str, opts: &Options) -> io::Result<SessionReport> {
    let mut report = SessionReport {
        session: session.to_string(),
        ..Default::default()
    };
    let aux = session == AUX_SESSION;
    let path = transcript_path(root, session);
    if !path.is_file() {
        report.skipped = Some("missing".into());
        return Ok(report);
    }
    report.before_bytes = fs::metadata(&path)?.len();
    let (rows, raw_bytes) = match read_rows_with_raw(&path) {
        Ok(result) => result,
        Err(error) if error.kind() == io::ErrorKind::InvalidData => {
            report.skipped = Some("not-jsonl".into());
            return Ok(report);
        }
        Err(error) => return Err(error),
    };
    report.rows_before = rows.len();
    if rows.is_empty() {
        report.skipped = Some("empty".into());
        return Ok(report);
    }

    let range = if aux {
        rows.len().saturating_sub(opts.aux_keep.max(1))..rows.len()
    } else {
        0..rows.len()
    };
    let mut lines: Vec<Vec<u8>> = Vec::with_capacity(range.len());
    let mut lengths: Vec<u64> = Vec::with_capacity(range.len());
    let mut logical_sizes: Vec<u64> = Vec::with_capacity(range.len());
    let mut first_ts = None;
    let mut last_ts = None;
    for mut row in rows[range].iter().cloned() {
        let ts = row_timestamp(&row);
        first_ts = first_ts.or(ts);
        last_ts = ts.or(last_ts);
        let (line, logical) = if aux {
            // The aux ring is a UI journal: keep only the newest rows and the
            // fields the aux panel renders.
            let mut line = json_stringify_or_undefined(&compact_aux_row(&row)).into_bytes();
            line.push(b'\n');
            let size = line.len() as u64;
            (line, size)
        } else {
            prepare_line(root, &mut row, opts, &mut report)
        };
        lengths.push(line.len() as u64);
        logical_sizes.push(logical);
        lines.push(line);
    }

    let mut start = 0usize;
    let mut total: u64 = lengths.iter().sum();
    if !aux && opts.max_session_bytes > 0 {
        let keep = opts.keep_recent_rows.min(lines.len());
        while total > opts.max_session_bytes && lines.len() - start > keep {
            total = total.saturating_sub(lengths[start]);
            start += 1;
        }
        report.trimmed = start;
    }
    let bytes: Vec<u8> = lines[start..].iter().flatten().copied().collect();
    report.rows_after = lines.len() - start;
    report.after_bytes = bytes.len() as u64;
    let changed = bytes != raw_bytes;
    if changed {
        if let Some(dir) = &opts.backup_dir {
            backup_file(&path, dir)?;
        }
        write_atomic(&path, &bytes)?;
    }

    if aux {
        if changed {
            index_db::remove_session(root, &file_stem(&path));
        }
        return Ok(report);
    }

    // Rebuild the byte ledger only when the file changed or the index is missing/stale.
    let session_key = file_stem(&path);
    let (file_bytes, mtime) = index_db::path_stamp(&path).unwrap_or((bytes.len() as u64, 0));
    let needs_index =
        changed || index_db::sizes_if_fresh(root, &session_key, file_bytes, mtime).is_none();
    if needs_index {
        let ends = lines[start..].iter().fold(Vec::new(), |mut ends, line| {
            let previous = ends.last().copied().unwrap_or(0u64);
            ends.push(previous + line.len() as u64);
            ends
        });
        let mut meta = index_db::rows_from_encoded(&bytes, &ends, 0);
        for (index, row) in meta.iter_mut().enumerate() {
            if let Some(size) = logical_sizes.get(start + index) {
                row.bytes = *size;
            }
        }
        let _ = index_db::replace_session(root, &session_key, file_bytes, mtime, &meta);
    }
    if changed || !manifest_path(root, session).is_file() {
        write_manifest(
            root,
            session,
            &path,
            report.rows_after,
            report.after_bytes,
            first_ts,
            last_ts,
            opts,
        )?;
    }
    Ok(report)
}

/// Keeps only the newest `keep` rows of `__aux__`. Idempotent and cheap when
/// the file is already inside the ring.
pub fn enforce_aux_ring(root: &Path, keep: usize) -> io::Result<bool> {
    let path = transcript_path(root, AUX_SESSION);
    if !path.is_file() {
        return Ok(false);
    }
    let file = File::open(&path)?;
    let mut reader = BufReader::new(file);
    let mut lines: std::collections::VecDeque<Vec<u8>> = std::collections::VecDeque::new();
    let mut line = Vec::new();
    let mut trimmed = false;
    let mut changed = false;
    loop {
        line.clear();
        let count = reader.read_until(b'\n', &mut line)?;
        if count == 0 {
            break;
        }
        while line
            .last()
            .is_some_and(|byte| *byte == b'\n' || *byte == b'\r')
        {
            line.pop();
        }
        if line.iter().all(|byte| byte.is_ascii_whitespace()) {
            continue;
        }
        let compacted = match json_parse(&String::from_utf8_lossy(&line)) {
            Ok(value) => json_stringify_or_undefined(&compact_aux_row(&value)).into_bytes(),
            Err(_) => line.clone(),
        };
        let same = compacted == line;
        changed |= !same;
        lines.push_back(compacted);
        if lines.len() > keep.max(1) {
            lines.pop_front();
            trimmed = true;
        }
    }
    if !trimmed && !changed {
        return Ok(false);
    }
    let mut bytes = Vec::new();
    for line in lines {
        bytes.extend_from_slice(&line);
        bytes.push(b'\n');
    }
    write_atomic(&path, &bytes)?;
    index_db::remove_session(root, &file_stem(&path));
    Ok(true)
}

/// Removes aux run journals older than `ttl`. Returns how many files went away.
pub fn prune_aux_runs(dir: &Path, now: SystemTime, ttl: Duration) -> usize {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != "jsonl") {
            continue;
        }
        let old = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age >= ttl);
        if old && fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Runs the whole migration. `only` limits sessions; empty means every `.json`
/// transcript (including `__aux__`, which uses the ring rules).
pub fn maintain_all(root: &Path, only: &[String], opts: &Options) -> io::Result<RunReport> {
    let mut report = RunReport::default();
    let mut sessions: Vec<String> = if only.is_empty() {
        match fs::read_dir(root) {
            Ok(entries) => entries
                .flatten()
                .filter_map(|entry| {
                    let path = entry.path();
                    if path.extension().is_some_and(|ext| ext == "json") {
                        Some(file_stem(&path))
                    } else {
                        None
                    }
                })
                .collect(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(error),
        }
    } else {
        only.to_vec()
    };
    sessions.sort();
    for session in sessions {
        let session_report = maintain_session(root, &session, opts)?;
        if session == AUX_SESSION {
            report.aux = Some(session_report);
        } else {
            report.sessions.push(session_report);
        }
    }
    let now = UNIX_EPOCH + Duration::from_millis(opts.now_ms.max(0) as u64);
    let gc = chat_history_blob::gc(root, now, chat_history_blob::DEFAULT_BLOB_TTL);
    report.blobs = Some(BlobReport {
        scanned: gc.scanned,
        referenced: gc.referenced,
        removed: gc.removed,
        failed: gc.failed,
    });
    Ok(report)
}

/// Convenience for the aux ring: the ring only considers rows, not bytes.
pub fn aux_ring_report(root: &Path, keep: usize) -> io::Result<Option<SessionReport>> {
    if !transcript_path(root, AUX_SESSION).is_file() {
        return Ok(None);
    }
    let path = transcript_path(root, AUX_SESSION);
    let before = fs::metadata(&path)?.len();
    let rows_before = count_rows(&path)?;
    enforce_aux_ring(root, keep)?;
    let after = fs::metadata(&path)?.len();
    Ok(Some(SessionReport {
        session: AUX_SESSION.to_string(),
        before_bytes: before,
        after_bytes: after,
        rows_before,
        rows_after: count_rows(&path)?,
        ..Default::default()
    }))
}

pub fn count_rows(path: &Path) -> io::Result<usize> {
    let mut count = 0;
    visit_transcript(path, |_| count += 1)?;
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat_history_blob::CONTENT_MAX_BYTES;

    fn temp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "multicc-maintenance-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_rows(path: &Path, rows: &[JsValue]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let mut file = File::create(path).unwrap();
        for row in rows {
            file.write_all(json_stringify_or_undefined(row).as_bytes())
                .unwrap();
            file.write_all(b"\n").unwrap();
        }
    }

    fn ts(days_ago: i64, now: i64) -> i64 {
        now - days_ago * DAY_MS
    }

    #[test]
    fn ages_warm_and_cold_rows_and_keeps_replay_fields() {
        let root = temp_root("age");
        let now = 1_800_000_000_000i64;
        let rows = vec![
            JsValue::object(vec![
                ("id", JsValue::string("u1")),
                ("role", JsValue::string("user")),
                ("ts", JsValue::Number(ts(10, now) as f64)),
                ("content", JsValue::string("旧指令")),
                ("taskId", JsValue::string("t1")),
            ]),
            JsValue::object(vec![
                ("id", JsValue::string("a1")),
                ("role", JsValue::string("assistant")),
                ("ts", JsValue::Number(ts(40, now) as f64)),
                ("content", JsValue::string("旧回复")),
                (
                    "tools",
                    JsValue::Array(vec![
                        JsValue::object(vec![("name", JsValue::string("Bash"))]),
                        JsValue::object(vec![("name", JsValue::string("Bash"))]),
                    ]),
                ),
                ("contextTrace", JsValue::string("trace")),
                ("timeline", JsValue::Array(vec![])),
            ]),
        ];
        write_rows(&transcript_path(&root, "s1"), &rows);
        let opts = Options {
            now_ms: now,
            ..Default::default()
        };
        let report = maintain_session(&root, "s1", &opts).unwrap();
        assert_eq!(report.aged_warm, 1);
        assert_eq!(report.aged_cold, 1);
        let aged = read_rows(&transcript_path(&root, "s1")).unwrap();
        assert_eq!(aged.len(), 2);
        let warm = &aged[0];
        assert_eq!(warm.get("aged"), Some(&JsValue::string("warm")));
        assert!(warm.get("contextTrace").is_none());
        assert_eq!(warm.get("taskId"), Some(&JsValue::string("t1")));
        assert_eq!(warm.get("content"), Some(&JsValue::string("旧指令")));
        let cold = &aged[1];
        assert_eq!(cold.get("aged"), Some(&JsValue::string("cold")));
        assert_eq!(cold.get("archivedTools"), Some(&JsValue::Number(2.0)));
        assert!(cold.get("tools").is_none());
        assert_eq!(cold.get("content"), Some(&JsValue::string("旧回复")));
        assert!(manifest_path(&root, "s1").is_file());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn trims_oldest_whole_rows_but_keeps_recent_ones() {
        let root = temp_root("trim");
        let now = 1_800_000_000_000i64;
        let rows: Vec<JsValue> = (0..10)
            .map(|index| {
                JsValue::object(vec![
                    ("id", JsValue::string(&format!("m{index}"))),
                    ("role", JsValue::string("user")),
                    ("ts", JsValue::Number(now as f64)),
                    ("content", JsValue::string(&"x".repeat(1000))),
                ])
            })
            .collect();
        write_rows(&transcript_path(&root, "s1"), &rows);
        let opts = Options {
            now_ms: now,
            max_session_bytes: 2500,
            keep_recent_rows: 2,
            ..Default::default()
        };
        let report = maintain_session(&root, "s1", &opts).unwrap();
        assert_eq!(report.trimmed, 8);
        assert_eq!(report.rows_after, 2);
        let kept = read_rows(&transcript_path(&root, "s1")).unwrap();
        assert_eq!(
            kept.iter()
                .map(|row| row.get("id").cloned().unwrap())
                .collect::<Vec<_>>(),
            vec![JsValue::string("m8"), JsValue::string("m9")]
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn aux_ring_keeps_only_the_newest_rows() {
        let root = temp_root("aux");
        let rows: Vec<JsValue> = (0..250)
            .map(|index| {
                JsValue::object(vec![
                    ("role", JsValue::string("user")),
                    ("content", JsValue::string(&format!("row-{index}"))),
                ])
            })
            .collect();
        write_rows(&transcript_path(&root, AUX_SESSION), &rows);
        assert!(enforce_aux_ring(&root, DEFAULT_AUX_KEEP).unwrap());
        assert_eq!(
            count_rows(&transcript_path(&root, AUX_SESSION)).unwrap(),
            DEFAULT_AUX_KEEP
        );
        assert!(!enforce_aux_ring(&root, DEFAULT_AUX_KEEP).unwrap());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn maintenance_is_idempotent() {
        let root = temp_root("idempotent");
        let now = 1_800_000_000_000i64;
        let rows = vec![JsValue::object(vec![
            ("id", JsValue::string("a")),
            ("role", JsValue::string("assistant")),
            ("ts", JsValue::Number(ts(20, now) as f64)),
            ("content", JsValue::string("正文")),
            ("contextTrace", JsValue::string("trace")),
        ])];
        write_rows(&transcript_path(&root, "s1"), &rows);
        let opts = Options {
            now_ms: now,
            ..Default::default()
        };
        let first = maintain_session(&root, "s1", &opts).unwrap();
        let path = transcript_path(&root, "s1");
        let manifest = manifest_path(&root, "s1");
        let first_mtime = fs::metadata(&path).unwrap().modified().unwrap();
        let first_manifest_mtime = fs::metadata(&manifest).unwrap().modified().unwrap();
        #[cfg(unix)]
        let first_ino = {
            use std::os::unix::fs::MetadataExt;
            fs::metadata(&path).unwrap().ino()
        };
        let backup_dir = root.join("backups");
        let second_opts = Options {
            backup_dir: Some(backup_dir.clone()),
            ..opts
        };
        let second = maintain_session(&root, "s1", &second_opts).unwrap();
        assert_eq!(first.after_bytes, second.after_bytes);
        assert_eq!(first.rows_after, second.rows_after);
        assert_eq!(
            fs::metadata(&path).unwrap().modified().unwrap(),
            first_mtime,
            "unchanged transcript should not be rewritten"
        );
        assert_eq!(
            fs::metadata(&manifest).unwrap().modified().unwrap(),
            first_manifest_mtime,
            "unchanged manifest should not be rewritten"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(
                fs::metadata(&path).unwrap().ino(),
                first_ino,
                "unchanged transcript inode should stay intact"
            );
        }
        assert!(
            !backup_dir.exists(),
            "unchanged transcript should not create backup files"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn content_cap_is_applied_during_maintenance() {
        let root = temp_root("content-cap");
        let now = 1_800_000_000_000i64;
        let rows = vec![JsValue::object(vec![
            ("role", JsValue::string("user")),
            ("ts", JsValue::Number(now as f64)),
            (
                "content",
                JsValue::string(&"y".repeat(CONTENT_MAX_BYTES + 1024)),
            ),
        ])];
        write_rows(&transcript_path(&root, "s1"), &rows);
        let opts = Options {
            now_ms: now,
            ..Default::default()
        };
        let report = maintain_session(&root, "s1", &opts).unwrap();
        assert_eq!(report.truncated, 1);
        assert!(report.after_bytes < CONTENT_MAX_BYTES as u64 + 1024);
        let _ = fs::remove_dir_all(&root);
    }
}

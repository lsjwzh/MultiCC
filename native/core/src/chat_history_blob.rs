//! Blob sidecar storage and per-row size limits for JSONL transcripts.
//!
//! Large `tools` / `contextTrace` payloads are the dominant reason a chat
//! transcript reaches hundreds of megabytes while the visible `content` stays
//! tiny. Rows are stored with those fields replaced by
//! `{"$blob":"<sha256>","bytes":N}`; the payload lives once under
//! `chat_history/blobs/<sha[:2]>/<sha>.json.gz` and is inflated on read.
//!
//! Limits are applied in this order:
//!   1. > 128 KiB (`tools`/`contextTrace`) or > 256 KiB (`content`) → truncated
//!      in place, row marked `truncated: true`;
//!   2. >= 4 KiB → externalized to a blob;
//!   3. otherwise kept inline.
//!
//! The logical (pre-transform) serialized size is returned so the display byte
//! budget keeps charging what the caller would have materialized.

use crate::js::{json_parse, json_stringify, json_stringify_or_undefined, JsString, JsValue};
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

pub const BLOB_MIN_BYTES: usize = 4 * 1024;
pub const TOOLS_MAX_BYTES: usize = 128 * 1024;
pub const TRACE_MAX_BYTES: usize = 128 * 1024;
pub const CONTENT_MAX_BYTES: usize = 256 * 1024;
pub const BLOB_KEY: &str = "$blob";
pub const DEFAULT_BLOB_TTL: Duration = Duration::from_secs(7 * 24 * 60 * 60);

pub fn blob_root(chat_history_root: &Path) -> PathBuf {
    chat_history_root.join("blobs")
}

fn blob_path(root: &Path, sha: &str) -> PathBuf {
    let prefix = sha.get(..2).unwrap_or("00");
    blob_root(root).join(prefix).join(format!("{sha}.json.gz"))
}

/// Writes one JSON payload (gzip) and returns its content hash. Existing blobs
/// are reused, which keeps the operation idempotent across retries.
pub fn put_blob(root: &Path, raw: &[u8]) -> io::Result<String> {
    let sha = format!("{:x}", Sha256::digest(raw));
    let path = blob_path(root, &sha);
    if path.is_file() {
        return Ok(sha);
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(raw)?;
    let compressed = encoder.finish()?;
    let temp = path.with_extension("gz.tmp");
    fs::write(&temp, &compressed)?;
    fs::rename(&temp, &path)?;
    Ok(sha)
}

pub fn read_blob(root: &Path, sha: &str) -> io::Result<Vec<u8>> {
    if sha.len() != 64 || !sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid blob id",
        ));
    }
    let file = fs::File::open(blob_path(root, sha))?;
    let mut decoder = GzDecoder::new(file);
    let mut raw = Vec::new();
    decoder.read_to_end(&mut raw)?;
    Ok(raw)
}

fn field_mut<'a>(value: &'a mut JsValue, key: &str) -> Option<&'a mut JsValue> {
    match value {
        JsValue::Object(entries) => entries
            .iter_mut()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value),
        _ => None,
    }
}

fn set_field(value: &mut JsValue, key: &'static str, field: JsValue) {
    if let JsValue::Object(entries) = value {
        if let Some(entry) = entries.iter_mut().find(|(name, _)| name == key) {
            entry.1 = field;
        } else {
            entries.push((JsString::from(key), field));
        }
    }
}

fn blob_ref(sha: &str, size: usize) -> JsValue {
    JsValue::object(vec![
        (BLOB_KEY, JsValue::string(sha)),
        ("bytes", JsValue::Number(size as f64)),
    ])
}

fn truncated_placeholder(original: &JsValue, size: usize) -> JsValue {
    let marker = JsValue::object(vec![
        ("truncated", JsValue::Bool(true)),
        ("bytes", JsValue::Number(size as f64)),
    ]);
    if matches!(original, JsValue::Array(_)) {
        JsValue::Array(vec![marker])
    } else {
        marker
    }
}

fn serialized_len(value: &JsValue) -> usize {
    json_stringify(value).map(|text| text.len()).unwrap_or(0)
}

fn cap_array_items(items: &mut Vec<JsValue>, cap: usize) -> bool {
    let mut kept = Vec::new();
    let mut used = 2usize;
    let mut dropped = 0usize;
    let mut original_bytes = 2usize;
    for item in items.drain(..) {
        let size = serialized_len(&item) + 1;
        original_bytes = original_bytes.saturating_add(size);
        if used.saturating_add(size).saturating_add(64) > cap {
            dropped += 1;
            continue;
        }
        used += size;
        kept.push(item);
    }
    if dropped > 0 {
        let (name, number) = if kept.is_empty() {
            ("bytes", original_bytes)
        } else {
            ("dropped", dropped)
        };
        kept.push(JsValue::object(vec![
            ("truncated", JsValue::Bool(true)),
            (name, JsValue::Number(number as f64)),
        ]));
    }
    *items = kept;
    dropped > 0
}

pub(crate) fn truncate_field(field: &mut JsValue, cap: usize) -> bool {
    let size = serialized_len(field);
    if size <= cap {
        return false;
    }
    let placeholder = truncated_placeholder(field, size);
    match field {
        JsValue::Array(items) => {
            let mut taken = std::mem::take(items);
            if cap_array_items(&mut taken, cap) {
                *field = JsValue::Array(taken);
            } else {
                *field = placeholder;
            }
        }
        JsValue::String(text) => {
            // Measure the encoded prefix too: JSON escapes can exceed its UTF-8 size.
            let value = text.to_string_lossy();
            let mut lower = 0;
            let mut upper = cap.min(value.len());
            while lower < upper {
                let midpoint = lower + (upper - lower).div_ceil(2);
                let end = value.floor_char_boundary(midpoint);
                let candidate = JsValue::string(&format!("{}…", &value[..end]));
                if serialized_len(&candidate) <= cap {
                    lower = midpoint;
                } else {
                    upper = midpoint - 1;
                }
            }
            *field = JsValue::string(&format!("{}…", &value[..value.floor_char_boundary(lower)]));
        }
        _ => *field = placeholder,
    }
    true
}

/// Applies limits + blob externalization to one row in place. Returns the
/// logical serialized size measured *before* the transform and whether the row
/// was truncated.
pub fn prepare_row(root: &Path, value: &mut JsValue) -> (u64, bool) {
    prepare_row_with(root, value, true)
}

/// Same limits, but `externalize = false` keeps medium payloads inline. That is
/// what migrations against a still-running old addon need: only the new reader
/// understands `$blob`, so an offline rewrite must not introduce references it
/// cannot inflate.
pub fn prepare_row_with(root: &Path, value: &mut JsValue, externalize: bool) -> (u64, bool) {
    let logical = json_stringify_or_undefined(value).len() as u64;
    let mut truncated = false;
    for (key, cap) in [
        ("tools", TOOLS_MAX_BYTES),
        ("contextTrace", TRACE_MAX_BYTES),
    ] {
        let Some(field) = field_mut(value, key) else {
            continue;
        };
        if truncate_field(field, cap) {
            truncated = true;
        } else if externalize && serialized_len(field) >= BLOB_MIN_BYTES {
            if let Some(serialized) = json_stringify(field) {
                if let Ok(sha) = put_blob(root, serialized.as_bytes()) {
                    let size = serialized.len();
                    *field = blob_ref(&sha, size);
                }
            }
        }
    }
    if let Some(content) = field_mut(value, "content") {
        if truncate_field(content, CONTENT_MAX_BYTES) {
            truncated = true;
        }
    }
    if truncated {
        set_field(value, "truncated", JsValue::Bool(true));
    }
    (logical, truncated)
}

fn expand_field(root: &Path, field: &mut JsValue) {
    let sha = match field {
        JsValue::Object(entries) => entries.iter().find_map(|(name, value)| {
            if name == BLOB_KEY {
                match value {
                    JsValue::String(sha) => Some(sha.to_string_lossy()),
                    _ => None,
                }
            } else {
                None
            }
        }),
        _ => None,
    };
    let Some(sha) = sha else {
        return;
    };
    if let Ok(raw) = read_blob(root, &sha) {
        if let Ok(parsed) = json_parse(&String::from_utf8_lossy(&raw)) {
            *field = parsed;
        }
    }
}

/// Inflates `$blob` references inside one parsed row. Failures leave the
/// reference untouched so a read never fails just because a blob is missing.
pub fn expand_row(root: &Path, value: &mut JsValue) {
    for key in ["tools", "contextTrace"] {
        if let Some(field) = field_mut(value, key) {
            expand_field(root, field);
        }
    }
}

pub fn row_has_blob_text(line: &str) -> bool {
    line.contains("\"$blob\"")
}

/// Inflates blob references inside a `serde_json` row (message-page path).
pub fn expand_serde(root: &Path, value: &mut serde_json::Value) {
    let Some(object) = value.as_object_mut() else {
        return;
    };
    for key in ["tools", "contextTrace"] {
        let Some(field) = object.get_mut(key) else {
            continue;
        };
        let sha = field.get(BLOB_KEY).and_then(|value| value.as_str());
        let Some(sha) = sha else {
            continue;
        };
        if let Ok(raw) = read_blob(root, sha) {
            if let Ok(parsed) = serde_json::from_slice::<serde_json::Value>(&raw) {
                *field = parsed;
            }
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct GcReport {
    pub scanned: usize,
    pub referenced: usize,
    pub removed: usize,
    pub failed: usize,
}

/// Deletes blobs that are older than `ttl` and no longer referenced by any
/// transcript under `root` (JSONL rows or segmented files).
pub fn gc(root: &Path, now: SystemTime, ttl: Duration) -> GcReport {
    let mut report = GcReport::default();
    let blobs = blob_root(root);
    if !blobs.is_dir() {
        return report;
    }
    let mut referenced = std::collections::HashSet::new();
    collect_references(root, &blobs, &mut referenced, &mut report);
    report.referenced = referenced.len();
    let mut stack = vec![blobs];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let Some(sha) = name.strip_suffix(".json.gz") else {
                continue;
            };
            report.scanned += 1;
            if referenced.contains(sha) {
                continue;
            }
            let old = entry
                .metadata()
                .and_then(|metadata| metadata.modified())
                .ok()
                .and_then(|modified| now.duration_since(modified).ok())
                .is_some_and(|age| age >= ttl);
            if !old {
                continue;
            }
            if fs::remove_file(&path).is_ok() {
                report.removed += 1;
            } else {
                report.failed += 1;
            }
        }
    }
    report
}

fn collect_references(
    root: &Path,
    blobs: &Path,
    referenced: &mut std::collections::HashSet<String>,
    report: &mut GcReport,
) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path == blobs {
            continue;
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            collect_references(&path, blobs, referenced, report);
            continue;
        }
        if !path.extension().is_some_and(|ext| ext == "json") {
            continue;
        }
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        scan_refs(&bytes, referenced);
    }
}

fn scan_refs(bytes: &[u8], referenced: &mut std::collections::HashSet<String>) {
    let needle = b"\"$blob\":\"";
    let mut start = 0usize;
    while let Some(found) = find(&bytes[start..], needle) {
        let at = start + found + needle.len();
        let end = at.saturating_add(64);
        if end <= bytes.len() {
            let candidate = &bytes[at..end];
            if candidate.iter().all(|byte| byte.is_ascii_hexdigit()) {
                if let Ok(sha) = std::str::from_utf8(candidate) {
                    referenced.insert(sha.to_string());
                }
            }
        }
        start = at;
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    memchr::memmem::find(haystack, needle)
}

/// Encodes rows after applying limits/externalization. Returns the stored
/// bytes, cumulative physical line ends, and logical sizes (oldest first).
pub fn encode_rows(root: &Path, messages: &mut [JsValue]) -> (Vec<u8>, Vec<u64>, Vec<u64>) {
    let mut bytes = Vec::new();
    let mut ends = Vec::with_capacity(messages.len());
    let mut logical = Vec::with_capacity(messages.len());
    for message in messages.iter_mut() {
        let (size, _) = prepare_row(root, message);
        logical.push(size);
        bytes.extend_from_slice(json_stringify_or_undefined(message).as_bytes());
        bytes.push(b'\n');
        ends.push(bytes.len() as u64);
    }
    (bytes, ends, logical)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "multicc-blob-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn row(tools: &str, trace: &str, content: &str) -> JsValue {
        JsValue::object(vec![
            ("role", JsValue::string("assistant")),
            ("content", JsValue::string(content)),
            (
                "tools",
                JsValue::Array(vec![JsValue::object(vec![
                    ("name", JsValue::string("Bash")),
                    ("output", JsValue::string(tools)),
                ])]),
            ),
            ("contextTrace", JsValue::string(trace)),
        ])
    }

    #[test]
    fn externalizes_only_fields_at_or_above_the_threshold() {
        let root = temp_root("externalize");
        let small = "x".repeat(100);
        let big = "工".repeat(20_000);
        let mut message = row(&small, &big, "hello");
        let (logical, truncated) = prepare_row(&root, &mut message);
        assert!(!truncated);
        assert!(logical > 60_000);
        // small tools stay inline, large trace becomes a blob reference.
        let tools = message.get("tools").unwrap();
        assert!(matches!(tools, JsValue::Array(_)));
        let trace = message.get("contextTrace").unwrap();
        let sha = match trace.get(BLOB_KEY) {
            Some(JsValue::String(sha)) => sha.to_string_lossy(),
            other => panic!("expected a blob reference, got {other:?}"),
        };
        assert_eq!(sha.len(), 64);
        let mut stored = trace.clone();
        expand_field(&root, &mut stored);
        assert_eq!(stored, JsValue::string(&big));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn truncates_oversized_tools_and_marks_the_row() {
        let root = temp_root("truncate");
        let huge = "x".repeat(TOOLS_MAX_BYTES + 4096);
        let mut message = row(&huge, "", "hello");
        let (_, truncated) = prepare_row(&root, &mut message);
        assert!(truncated);
        assert_eq!(message.get("truncated"), Some(&JsValue::Bool(true)));
        let tools = message.get("tools").unwrap();
        let JsValue::Array(items) = tools else {
            panic!("tools placeholder must stay an array");
        };
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].get("truncated"), Some(&JsValue::Bool(true)));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn gc_keeps_referenced_and_fresh_blobs() {
        let root = temp_root("gc");
        let sha = put_blob(&root, b"{\"a\":1}").unwrap();
        let live = format!("{{\"tools\":{{\"$blob\":\"{sha}\",\"bytes\":7}}}}\n");
        fs::write(root.join("s.json"), live).unwrap();
        let now = SystemTime::now();
        let report = gc(
            &root,
            now + Duration::from_secs(9 * 24 * 60 * 60),
            DEFAULT_BLOB_TTL,
        );
        assert_eq!(report.referenced, 1);
        assert_eq!(report.removed, 0);

        fs::write(root.join("s.json"), "{}\n").unwrap();
        let report = gc(
            &root,
            now + Duration::from_secs(9 * 24 * 60 * 60),
            DEFAULT_BLOB_TTL,
        );
        assert_eq!(report.removed, 1);
        assert!(read_blob(&root, &sha).is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn encode_rows_returns_logical_sizes_and_compact_bytes() {
        let root = temp_root("encode");
        let big = "y".repeat(50_000);
        let mut messages = vec![row("", &big, "正文")];
        let (bytes, ends, logical) = encode_rows(&root, &mut messages);
        assert_eq!(logical.len(), 1);
        assert!(logical[0] > 50_000);
        assert!(
            bytes.len() < 2_000,
            "blob row should be tiny, got {}",
            bytes.len()
        );
        assert_eq!(ends, vec![bytes.len() as u64]);
        let line = String::from_utf8_lossy(&bytes);
        assert!(row_has_blob_text(&line));
        let mut parsed = json_parse(line.trim_end()).unwrap();
        expand_row(&root, &mut parsed);
        assert_eq!(parsed.get("contextTrace"), Some(&JsValue::string(&big)));
        let _ = fs::remove_dir_all(&root);
    }
}

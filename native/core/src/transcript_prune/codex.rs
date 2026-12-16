//! On-disk Codex rollout JSONL image governance.
//!
//! Runs before resuming a Codex thread so oversized historical tool-output
//! images (`input_image` / `image_url` / `image` inside `function_call_output`
//! or `custom_tool_call_output`) do not snowball across turns or repeatedly
//! invalidate prefix prompt caches at the proxy layer.
//!
//! Guarantees:
//! - Fast-path stat check: files at or below `trigger_bytes` are never read.
//! - Untouched lines (metadata, user messages, calls, text outputs, and recent
//!   kept tool images) are preserved byte-for-byte verbatim.
//! - User-uploaded images (`payload.type == "message"`) are never pruned.
//! - Atomic replacement guarded by pre-rename metadata verification so a
//!   concurrent writer is never clobbered.

use serde_json::{json, Value};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

pub const DEFAULT_CODEX_TRIGGER_BYTES: u64 = 12 * 1024 * 1024;
pub const DEFAULT_CODEX_TARGET_BYTES: u64 = 8 * 1024 * 1024;
pub const DEFAULT_CODEX_KEEP_RECENT_TOOL_IMAGES: usize = 1;
const MIN_CANDIDATE_LINE_BYTES: usize = 16 * 1024;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug)]
pub struct CodexPruneOptions {
    pub trigger_bytes: u64,
    pub target_bytes: u64,
    pub keep_recent_tool_image_outputs: usize,
    pub dry_run: bool,
}

impl Default for CodexPruneOptions {
    fn default() -> Self {
        Self {
            trigger_bytes: DEFAULT_CODEX_TRIGGER_BYTES,
            target_bytes: DEFAULT_CODEX_TARGET_BYTES,
            keep_recent_tool_image_outputs: DEFAULT_CODEX_KEEP_RECENT_TOOL_IMAGES,
            dry_run: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodexPruneReport {
    pub file: PathBuf,
    pub before_bytes: u64,
    pub after_bytes: u64,
    pub pruned_images: usize,
    pub pruned_entries: usize,
    pub kept_images: usize,
    pub dry_run: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileBaseline {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    identity: (u64, u64),
}

fn read_baseline(path: &Path) -> Result<Option<FileBaseline>, String> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("codex_rollout_stat_failed: {e}")),
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err("codex_rollout_not_regular_file".to_owned());
    }
    #[cfg(unix)]
    let identity = {
        use std::os::unix::fs::MetadataExt;
        (meta.dev(), meta.ino())
    };
    Ok(Some(FileBaseline {
        len: meta.len(),
        modified: meta.modified().ok(),
        #[cfg(unix)]
        identity,
    }))
}

fn is_codex_image_part(part: &Value) -> bool {
    let Some(obj) = part.as_object() else {
        return false;
    };
    if matches!(
        obj.get("type").and_then(Value::as_str),
        Some("input_image" | "image_url" | "image")
    ) {
        return true;
    }
    obj.contains_key("image_url")
}

fn placeholder_for(part: &Value) -> Value {
    let bytes = serde_json::to_string(part).map_or(0, |s| s.len());
    let kb = bytes.max(1024).div_ceil(1024);
    json!({
        "type": "input_text",
        "text": format!("[multicc: omitted earlier tool image (~{kb} KB) to keep context within payload limit]"),
    })
}

fn count_output_images(output: &Value) -> usize {
    match output {
        Value::Array(items) => items.iter().filter(|p| is_codex_image_part(p)).count(),
        Value::String(text)
            if text.len() >= MIN_CANDIDATE_LINE_BYTES
                && text.trim_start().starts_with('[')
                && (text.contains("\"input_image\"")
                    || text.contains("\"image_url\"")
                    || text.contains("data:image/")) =>
        {
            serde_json::from_str::<Vec<Value>>(text).map_or(0, |items| {
                items.iter().filter(|p| is_codex_image_part(p)).count()
            })
        }
        _ => 0,
    }
}

fn rewrite_output_images(
    output: &mut Value,
    estimated_bytes: &mut u64,
    stop_at_bytes: u64,
    prune_whole_entry: bool,
) -> usize {
    match output {
        Value::Array(items) => {
            let mut pruned = 0usize;
            for part in items.iter_mut() {
                if !is_codex_image_part(part) {
                    continue;
                }
                if !prune_whole_entry && *estimated_bytes <= stop_at_bytes {
                    continue;
                }
                let old_len = serde_json::to_string(part).map_or(0, |s| s.len()) as u64;
                let replacement = placeholder_for(part);
                let new_len = serde_json::to_string(&replacement).map_or(0, |s| s.len()) as u64;
                *part = replacement;
                *estimated_bytes = estimated_bytes.saturating_sub(old_len.saturating_sub(new_len));
                pruned += 1;
            }
            pruned
        }
        Value::String(text) => {
            let Ok(mut items) = serde_json::from_str::<Vec<Value>>(text) else {
                return 0;
            };
            let mut pruned = 0usize;
            for part in items.iter_mut() {
                if !is_codex_image_part(part) {
                    continue;
                }
                if !prune_whole_entry && *estimated_bytes <= stop_at_bytes {
                    continue;
                }
                let old_len = serde_json::to_string(part).map_or(0, |s| s.len()) as u64;
                let replacement = placeholder_for(part);
                let new_len = serde_json::to_string(&replacement).map_or(0, |s| s.len()) as u64;
                *part = replacement;
                *estimated_bytes = estimated_bytes.saturating_sub(old_len.saturating_sub(new_len));
                pruned += 1;
            }
            if pruned > 0 {
                if let Ok(encoded) = serde_json::to_string(&items) {
                    *text = encoded;
                }
            }
            pruned
        }
        _ => 0,
    }
}

fn split_lines_preserving_eol(raw: &str) -> Vec<(&str, &str)> {
    let mut out = Vec::new();
    let bytes = raw.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            let content_end = if i > start && bytes[i - 1] == b'\r' {
                i - 1
            } else {
                i
            };
            out.push((&raw[start..content_end], &raw[content_end..=i]));
            start = i + 1;
        }
        i += 1;
    }
    if start < bytes.len() {
        out.push((&raw[start..], ""));
    }
    out
}

fn might_have_tool_image(line: &str) -> bool {
    line.len() >= MIN_CANDIDATE_LINE_BYTES
        && (line.contains("\"input_image\"")
            || line.contains("\"image_url\"")
            || line.contains("data:image/"))
}

struct ParsedCandidate {
    line_idx: usize,
    parsed: Value,
    image_count: usize,
}

/// Prune historical tool-output images in a Codex rollout JSONL file if its
/// size exceeds `options.trigger_bytes`.
pub fn prune_codex_rollout_file(
    path: &Path,
    options: &CodexPruneOptions,
) -> Result<Option<CodexPruneReport>, String> {
    let Some(baseline) = read_baseline(path)? else {
        return Ok(None);
    };
    if baseline.len <= options.trigger_bytes {
        return Ok(None);
    }

    let raw = fs::read_to_string(path).map_err(|e| format!("codex_rollout_read_failed: {e}"))?;
    let before_bytes = raw.len() as u64;
    if before_bytes <= options.trigger_bytes {
        return Ok(None);
    }

    let lines = split_lines_preserving_eol(&raw);
    let mut candidates: Vec<ParsedCandidate> = Vec::new();

    for (idx, (content, _eol)) in lines.iter().enumerate() {
        if !might_have_tool_image(content) {
            continue;
        }
        let Ok(parsed) = serde_json::from_str::<Value>(content) else {
            continue;
        };
        if parsed.get("type").and_then(Value::as_str) != Some("response_item") {
            continue;
        }
        let Some(payload) = parsed.get("payload") else {
            continue;
        };
        if !matches!(
            payload.get("type").and_then(Value::as_str),
            Some("function_call_output" | "custom_tool_call_output")
        ) {
            continue;
        }
        let Some(output) = payload.get("output") else {
            continue;
        };
        let count = count_output_images(output);
        if count > 0 {
            candidates.push(ParsedCandidate {
                line_idx: idx,
                parsed,
                image_count: count,
            });
        }
    }

    if candidates.is_empty() {
        return Ok(None);
    }

    let total_images: usize = candidates.iter().map(|c| c.image_count).sum();
    let protected_start = candidates
        .len()
        .saturating_sub(options.keep_recent_tool_image_outputs);
    let mut estimated_bytes = before_bytes;
    let mut pruned_images = 0usize;
    let mut pruned_entries = 0usize;
    let mut modified_flags = vec![false; candidates.len()];

    // Pass 1: prune oldest entries outside the protected tail down to target_bytes.
    for (ci, cand) in candidates[..protected_start].iter_mut().enumerate() {
        if estimated_bytes <= options.target_bytes {
            break;
        }
        if let Some(output) = cand.parsed.pointer_mut("/payload/output") {
            let pruned =
                rewrite_output_images(output, &mut estimated_bytes, options.target_bytes, true);
            if pruned > 0 {
                pruned_images += pruned;
                pruned_entries += 1;
                modified_flags[ci] = true;
            }
        }
    }

    // Pass 2 (safety valve): if file is STILL above trigger_bytes even after
    // pruning all older entries, prune inside protected entries image-by-image
    // from oldest to newest until <= trigger_bytes.
    if estimated_bytes > options.trigger_bytes {
        for (offset, cand) in candidates[protected_start..].iter_mut().enumerate() {
            if estimated_bytes <= options.trigger_bytes {
                break;
            }
            let ci = protected_start + offset;
            if let Some(output) = cand.parsed.pointer_mut("/payload/output") {
                let pruned = rewrite_output_images(
                    output,
                    &mut estimated_bytes,
                    options.trigger_bytes,
                    false,
                );
                if pruned > 0 {
                    pruned_images += pruned;
                    if !modified_flags[ci] {
                        pruned_entries += 1;
                        modified_flags[ci] = true;
                    }
                }
            }
        }
    }

    if pruned_images == 0 {
        return Ok(None);
    }

    let mut replacements: std::collections::HashMap<usize, String> =
        std::collections::HashMap::new();
    for (ci, cand) in candidates.into_iter().enumerate() {
        if !modified_flags[ci] {
            continue;
        }
        let encoded = serde_json::to_string(&cand.parsed)
            .map_err(|e| format!("codex_rollout_serialize_failed: {e}"))?;
        replacements.insert(cand.line_idx, encoded);
    }

    let mut rebuilt = String::with_capacity(estimated_bytes.min(before_bytes) as usize + 4096);
    for (idx, (content, eol)) in lines.iter().enumerate() {
        if let Some(updated) = replacements.get(&idx) {
            rebuilt.push_str(updated);
        } else {
            rebuilt.push_str(content);
        }
        rebuilt.push_str(eol);
    }
    let after_bytes = rebuilt.len() as u64;
    if after_bytes >= before_bytes {
        return Ok(None);
    }

    if !options.dry_run {
        let parent = path
            .parent()
            .ok_or_else(|| "codex_rollout_missing_parent".to_owned())?;
        let temp_path = parent.join(format!(
            ".multicc-prune-{}-{}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let write_result = (|| -> Result<(), String> {
            let mut open = OpenOptions::new();
            open.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                open.mode(0o600);
            }
            let mut file = open
                .open(&temp_path)
                .map_err(|e| format!("codex_rollout_temp_open_failed: {e}"))?;
            file.write_all(rebuilt.as_bytes())
                .map_err(|e| format!("codex_rollout_temp_write_failed: {e}"))?;
            file.sync_all()
                .map_err(|e| format!("codex_rollout_temp_sync_failed: {e}"))?;
            drop(file);

            let current = read_baseline(path)?;
            if current.as_ref() != Some(&baseline) {
                return Err("codex_rollout_changed_concurrently".to_owned());
            }
            fs::rename(&temp_path, path)
                .map_err(|e| format!("codex_rollout_rename_failed: {e}"))?;
            Ok(())
        })();
        if let Err(err) = write_result {
            let _ = fs::remove_file(&temp_path);
            return Err(err);
        }
    }

    Ok(Some(CodexPruneReport {
        file: path.to_path_buf(),
        before_bytes,
        after_bytes,
        pruned_images,
        pruned_entries,
        kept_images: total_images.saturating_sub(pruned_images),
        dry_run: options.dry_run,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_rollout(name: &str, content: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("multicc-codex-prune-{name}-{nonce}"));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rollout-2026-12-16-01999999.jsonl");
        fs::write(&path, content).unwrap();
        path
    }

    #[test]
    fn fast_path_skips_files_below_trigger() {
        let line = json!({"type": "session_meta", "payload": {"id": "t1"}}).to_string();
        let path = temp_rollout("small", &format!("{line}\n"));
        let report = prune_codex_rollout_file(&path, &CodexPruneOptions::default()).unwrap();
        assert!(report.is_none());
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn prunes_older_tool_images_preserving_recent_user_images_and_verbatim_lines() {
        let img = format!("data:image/png;base64,{}", "X".repeat(24_000));
        let meta =
            r#"{"type":"session_meta","payload":{"id":"t1","model_provider":"multicc_native"}}"#;
        let user_msg = json!({
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "user",
                "content": [
                    {"type": "input_text", "text": "user uploaded screenshot"},
                    {"type": "input_image", "image_url": img}
                ]
            }
        })
        .to_string();
        let call1 = r#"{"type":"response_item","payload":{"type":"custom_tool_call","call_id":"c1","name":"exec"}}"#;
        let out1 = json!({
            "type": "response_item",
            "payload": {
                "type": "custom_tool_call_output",
                "call_id": "c1",
                "output": [
                    {"type": "input_text", "text": "old text"},
                    {"type": "input_image", "image_url": img},
                    {"type": "input_image", "image_url": img}
                ]
            }
        })
        .to_string();
        let call2 = r#"{"type":"response_item","payload":{"type":"function_call","call_id":"c2","name":"view"}}"#;
        let out2 = json!({
            "type": "response_item",
            "payload": {
                "type": "function_call_output",
                "call_id": "c2",
                "output": [
                    {"type": "input_text", "text": "latest text"},
                    {"type": "input_image", "image_url": img}
                ]
            }
        })
        .to_string();

        let content = format!("{meta}\n{user_msg}\n{call1}\n{out1}\n{call2}\n{out2}\n");
        let path = temp_rollout("prune", &content);

        let options = CodexPruneOptions {
            trigger_bytes: 60_000,
            target_bytes: 55_000,
            keep_recent_tool_image_outputs: 1,
            dry_run: false,
        };
        let report = prune_codex_rollout_file(&path, &options)
            .unwrap()
            .expect("should prune older tool images");
        assert_eq!(report.pruned_images, 2);
        assert_eq!(report.pruned_entries, 1);
        assert_eq!(report.kept_images, 1);
        assert!(report.after_bytes < report.before_bytes);

        let after = fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = after.lines().collect();
        assert_eq!(lines.len(), 6);
        // Untouched lines stay byte-for-byte identical.
        assert_eq!(lines[0], meta);
        assert_eq!(lines[1], user_msg);
        assert_eq!(lines[2], call1);
        assert_eq!(lines[4], call2);
        assert_eq!(lines[5], out2);
        // Pruned line keeps call_id and text, replaces both images.
        let parsed_out1: Value = serde_json::from_str(lines[3]).unwrap();
        assert_eq!(parsed_out1["payload"]["call_id"], "c1");
        assert_eq!(parsed_out1["payload"]["output"][0]["text"], "old text");
        assert_eq!(parsed_out1["payload"]["output"][1]["type"], "input_text");
        assert_eq!(parsed_out1["payload"]["output"][2]["type"], "input_text");

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }
}

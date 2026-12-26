//! Append-only JSONL trajectory writer and persisted multi-turn session store
//! for MultiCC's built-in Rust coding & diagnostic agent.
use crate::types::Message;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    fs::{self, create_dir_all, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

pub fn append_jsonl(path: &Path, entry: &Value) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            create_dir_all(parent).map_err(|e| format!("create trace dir failed: {e}"))?;
        }
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| format!("open trace file failed: {e}"))?;
    let mut record = entry.clone();
    if let Some(obj) = record.as_object_mut() {
        obj.entry("ts".to_string())
            .or_insert_with(|| json!(chrono::Utc::now().timestamp_millis()));
    }
    writeln!(file, "{record}").map_err(|e| format!("write trace failed: {e}"))
}

#[derive(Serialize, Deserialize)]
struct StoredSession {
    version: u32,
    session_id: String,
    updated_at: i64,
    model: String,
    messages: Vec<Message>,
}

pub fn validate_session_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 96 {
        return None;
    }
    if trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        Some(trimmed.to_string())
    } else {
        None
    }
}

pub fn mint_session_id() -> String {
    match multicc_core::random_id::random_uuid_v4() {
        Ok(id) => format!("builtin-{id}"),
        Err(_) => format!("builtin-{}", chrono::Utc::now().timestamp_millis()),
    }
}

pub fn session_file(data_root: &Path, session_id: &str) -> Result<PathBuf, String> {
    let clean = validate_session_id(session_id)
        .ok_or_else(|| format!("invalid session id `{session_id}`"))?;
    Ok(data_root
        .join("builtin-sessions")
        .join(format!("{clean}.json")))
}

pub fn load_session_messages(data_root: &Path, session_id: &str) -> Result<Vec<Message>, String> {
    let path = session_file(data_root, session_id)?;
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let raw = fs::read_to_string(&path)
        .map_err(|e| format!("read session `{session_id}` failed: {e}"))?;
    let stored: StoredSession = serde_json::from_str(&raw)
        .map_err(|e| format!("decode session `{session_id}` failed: {e}"))?;
    Ok(stored.messages)
}

/// Persists multi-turn conversation messages atomically, folding aged oversized tool
/// outputs to their compact 1-line summaries so resumed turns stay token-frugal.
pub fn save_session_messages(
    data_root: &Path,
    session_id: &str,
    model: &str,
    messages: &[Message],
) -> Result<(), String> {
    let path = session_file(data_root, session_id)?;
    if let Some(parent) = path.parent() {
        create_dir_all(parent).map_err(|e| format!("create session dir failed: {e}"))?;
    }
    let max_turn = messages
        .iter()
        .filter_map(|m| match m {
            Message::ToolResults { turn, .. } => Some(*turn),
            _ => None,
        })
        .max()
        .unwrap_or(0);
    let cutoff = max_turn.saturating_sub(2);
    let mut compacted: Vec<Message> = messages
        .iter()
        .map(|msg| match msg {
            Message::ToolResults { turn, results } if *turn < cutoff => {
                let slim = results
                    .iter()
                    .map(|r| {
                        if r.content.len() > 600 {
                            let mut c = r.clone();
                            c.content = format!(
                                "[compacted turn {turn} output ({}B): {}]",
                                r.content.len(),
                                r.summary
                            );
                            c
                        } else {
                            r.clone()
                        }
                    })
                    .collect();
                Message::ToolResults {
                    turn: *turn,
                    results: slim,
                }
            }
            other => other.clone(),
        })
        .collect();

    // Keep at most the most recent 80 messages while preserving message-pair alignment.
    if compacted.len() > 80 {
        let mut start = compacted.len() - 80;
        while start < compacted.len() && !matches!(compacted[start], Message::User { .. }) {
            start += 1;
        }
        if start < compacted.len() {
            compacted.drain(0..start);
        }
    }

    let payload = StoredSession {
        version: 1,
        session_id: session_id.to_string(),
        updated_at: chrono::Utc::now().timestamp_millis(),
        model: model.to_string(),
        messages: compacted,
    };
    let encoded = serde_json::to_string(&payload)
        .map_err(|e| format!("encode session `{session_id}` failed: {e}"))?;
    let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
    fs::write(&tmp, encoded).map_err(|e| format!("write temp session failed: {e}"))?;
    fs::rename(&tmp, &path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("commit session `{session_id}` failed: {e}")
    })
}

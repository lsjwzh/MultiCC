//! Optional append-only JSONL trajectory writer for Aux agent runs.
use serde_json::{json, Value};
use std::{
    fs::{create_dir_all, OpenOptions},
    io::Write,
    path::Path,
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

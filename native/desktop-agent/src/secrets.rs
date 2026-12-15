//! Zero-context secret loader reading MultiCC's local secrets.json vault (P1-5).
//! Never logs or echoes secret values; strictly refuses symlinked vault files.
use serde_json::Value;
use std::path::{Path, PathBuf};

pub fn is_valid_secret_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

fn home_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn secrets_path() -> PathBuf {
    if let Ok(explicit) = std::env::var("MULTICC_SECRETS_FILE") {
        if !explicit.trim().is_empty() {
            return PathBuf::from(explicit);
        }
    }
    if let Ok(data_dir) = std::env::var("MULTICC_DATA_DIR") {
        if !data_dir.trim().is_empty() {
            return PathBuf::from(data_dir).join("secrets.json");
        }
    }
    home_dir().join(".multicc").join("secrets.json")
}

fn is_symlink_or_reparse(meta: &std::fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // FILE_ATTRIBUTE_REPARSE_POINT (0x400) catches junctions & symlinks on Windows.
        if meta.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    false
}

pub fn load_secret_from(path: &Path, secret_name: &str) -> Result<String, &'static str> {
    if !is_valid_secret_name(secret_name) {
        return Err("bad-arguments");
    }
    let meta = std::fs::symlink_metadata(path).map_err(|_| "secret-not-found")?;
    if is_symlink_or_reparse(&meta) {
        return Err("secret-symlink-refused");
    }
    if !meta.is_file() {
        return Err("secret-invalid-store");
    }
    let raw = std::fs::read_to_string(path).map_err(|_| "secret-invalid-store")?;
    let parsed: Value = serde_json::from_str(&raw).map_err(|_| "secret-invalid-store")?;
    let arr = parsed.as_array().ok_or("secret-invalid-store")?;
    for entry in arr {
        if entry.get("name").and_then(Value::as_str) == Some(secret_name) {
            if let Some(val) = entry.get("value").and_then(Value::as_str) {
                return Ok(val.to_string());
            }
        }
    }
    Err("secret-not-found")
}

pub fn load_secret(secret_name: &str) -> Result<String, &'static str> {
    load_secret_from(&secrets_path(), secret_name)
}

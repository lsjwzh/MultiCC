use crate::error::{MbError, MbResult};
use crate::paths;
use regex::Regex;
use serde_json::Value;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Opaque wrapper around a secret value so it can never be accidentally logged,
/// formatted into error messages, or serialized.
pub struct SecretString(String);

impl SecretString {
    pub fn new(value: String) -> Self {
        Self(value)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn char_len(&self) -> usize {
        self.0.chars().count()
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl fmt::Display for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

fn secret_name_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9_.-]{1,64}$").unwrap())
}

pub fn validate_secret_name(name: &str) -> MbResult<&str> {
    if !secret_name_re().is_match(name) {
        return Err(MbError::usage(
            "invalid secret name: must match ^[A-Za-z0-9_.-]{1,64}$",
        ));
    }
    Ok(name)
}

pub fn vault_path() -> PathBuf {
    if let Ok(explicit) = std::env::var("MULTICC_SECRETS_FILE") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    let base = std::env::var("MULTICC_DATA_DIR")
        .ok()
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| paths::home_dir().join(".multicc"));
    base.join("secrets.json")
}

pub fn load_secret(secret_name: &str) -> MbResult<SecretString> {
    load_secret_from_path(&vault_path(), secret_name)
}

pub fn load_secret_from_path(path: &Path, secret_name: &str) -> MbResult<SecretString> {
    validate_secret_name(secret_name)?;

    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(MbError::new(
                "secret_not_found",
                format!("secret `{secret_name}` not found (secrets vault does not exist)"),
            ));
        }
        Err(_) => {
            return Err(MbError::new(
                "vault_error",
                "unable to inspect secrets vault file",
            ));
        }
    };

    // Explicitly reject symlinks, directories, FIFOs, and non-regular files
    if !meta.file_type().is_file() {
        return Err(MbError::new(
            "vault_error",
            "secrets vault must be a regular file (symlinks are rejected)",
        ));
    }

    let bytes = fs::read(path)
        .map_err(|_| MbError::new("vault_error", "failed to read secrets vault file"))?;
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| MbError::new("vault_error", "secrets vault is not valid UTF-8"))?;
    let parsed: Value = serde_json::from_str(text)
        .map_err(|_| MbError::new("vault_error", "secrets vault is not valid JSON"))?;
    let rows = parsed.as_array().ok_or_else(|| {
        MbError::new(
            "vault_error",
            "secrets vault must contain a JSON array of secret entries",
        )
    })?;

    for row in rows {
        let Some(obj) = row.as_object() else {
            continue;
        };
        let Some(name) = obj.get("name").and_then(Value::as_str) else {
            continue;
        };
        if name == secret_name {
            let value = obj.get("value").and_then(Value::as_str).ok_or_else(|| {
                MbError::new(
                    "vault_error",
                    format!("secret `{secret_name}` entry has no string value"),
                )
            })?;
            return Ok(SecretString::new(value.to_string()));
        }
    }

    Err(MbError::new(
        "secret_not_found",
        format!("secret `{secret_name}` not found in secrets vault"),
    ))
}

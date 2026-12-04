//! Ordered native vault ownership. Host values are opaque handles: returning an
//! entry must retain its identity, while the store and all mutation decisions
//! remain native. Never hold a store borrow while calling host code.
mod memory_redaction;

use crate::js::JsString;
use sha2::{Digest, Sha256};
pub const NAME: &str = "^[A-Za-z_][A-Za-z0-9_]{0,63}$";
pub const LEGACY_NAME: &str = "^[A-Za-z0-9_.-]{1,64}$";
pub const NAME_RULE: &str = "name must be a valid env var identifier ([A-Za-z_][A-Za-z0-9_]*, 1-64 chars) so it can be injected as $NAME";
pub const MAX_ENTRIES: usize = 500;
pub const MAX_VALUE: usize = 64 * 1024;
pub const EXCLUDED: [&str; 5] = ["ANTHROPIC_", "CLAUDE_", "OPENAI_", "CODEX_", "MULTICC_"];
pub struct Store<T> {
    rows: Vec<(JsString, T, u64)>,
    serial: u64,
}
impl<T: Clone> Default for Store<T> {
    fn default() -> Self {
        Self {
            rows: Vec::new(),
            serial: 0,
        }
    }
}
impl<T: Clone> Store<T> {
    pub fn entries(&self) -> Vec<(JsString, T)> {
        self.rows
            .iter()
            .map(|(name, value, _)| (name.clone(), value.clone()))
            .collect()
    }
    pub fn get(&self, name: &JsString) -> Option<T> {
        self.rows
            .iter()
            .find(|(n, _, _)| n == name)
            .map(|(_, value, _)| value.clone())
    }
    pub fn len(&self) -> usize {
        self.rows.len()
    }
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
    pub fn insert(&mut self, name: JsString, value: T) {
        if let Some((_, existing, _)) = self.rows.iter_mut().find(|(n, _, _)| *n == name) {
            *existing = value;
        } else {
            self.serial = self.serial.saturating_add(1);
            self.rows.push((name, value, self.serial));
        }
    }
    pub fn remove(&mut self, name: &JsString) {
        self.rows.retain(|(n, _, _)| n != name);
    }
    pub fn clear(&mut self) {
        self.rows.clear();
    }
    /// A live Map iterator may observe entries inserted by an entry getter.
    /// Return a clone before entering V8 so no native borrow spans re-entry.
    pub fn next_after(&self, cursor: u64) -> Option<(u64, JsString, T)> {
        self.rows
            .iter()
            .find(|(_, _, serial)| *serial > cursor)
            .map(|(name, value, serial)| (*serial, name.clone(), value.clone()))
    }
}
pub fn digest(parts: &[(JsString, JsString)]) -> String {
    if parts.is_empty() {
        return String::new();
    }
    let mut hash = Sha256::new();
    for (name, value) in parts {
        hash.update(name.utf8_lossy_bytes());
        hash.update([0]);
        hash.update(value.utf8_lossy_bytes());
        hash.update([0]);
    }
    format!("{:x}", hash.finalize())
}

use crate::{
    js::{self, JsValue as V},
    provider_store, quota_guard, secret_audit, state_file, vault_metadata,
};
use chrono::{SecondsFormat, Utc};
use indexmap::IndexMap;
use serde_json::json;
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::Mutex,
    time::Instant,
};

pub fn valid_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    name.len() <= 64
        && bytes
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VaultError {
    Missing,
    Exists,
    Full,
    InvalidName,
    InvalidValue,
    Unavailable,
}

#[derive(Clone, Copy)]
pub struct AuditContext<'a> {
    pub source: &'a str,
    pub session_id: Option<&'a str>,
    pub turn_id: Option<&'a str>,
    pub task_id: Option<&'a str>,
}

pub struct Upsert<'a> {
    pub name: &'a str,
    pub value: &'a JsString,
    pub description: Option<&'a JsString>,
    pub source: &'a str,
    pub updated_by: Option<&'a JsString>,
}

/// The standalone owner uses the legacy durable file. Read-modify-write holds
/// the write guard through atomic replacement so failed writes cannot publish
/// an in-memory version and a reader sees either complete version.
pub struct FileVault {
    file: PathBuf,
    audit: PathBuf,
    writes: Mutex<()>,
}

impl FileVault {
    pub fn new(root: &Path) -> Self {
        Self {
            file: root.join("secrets.json"),
            audit: root.join("logs/secret-audit.jsonl"),
            writes: Mutex::new(()),
        }
    }

    fn read(&self) -> Result<IndexMap<String, V>, VaultError> {
        if fs::symlink_metadata(&self.file).is_ok_and(|m| !m.is_file()) {
            return Err(VaultError::Unavailable);
        }
        let bytes = match fs::read(&self.file) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(IndexMap::new()),
            Err(_) => return Err(VaultError::Unavailable),
        };
        let text = std::str::from_utf8(&bytes).map_err(|_| VaultError::Unavailable)?;
        let Ok(V::Array(rows)) = js::json_parse(text) else {
            return Err(VaultError::Unavailable);
        };
        let mut entries = IndexMap::new();
        for row in rows {
            let name = row
                .get("name")
                .filter(|value| js::truthy(value))
                .map(js::js_to_string)
                .map(|name| name.to_string_lossy())
                .ok_or(VaultError::Unavailable)?;
            if !vault_metadata::legacy_name(&name)
                || !matches!(row.get("value"), Some(V::String(_)))
            {
                return Err(VaultError::Unavailable);
            }
            entries.insert(name, row);
        }
        Ok(entries)
    }

    fn write<T>(
        &self,
        change: impl FnOnce(&mut IndexMap<String, V>) -> Result<(T, bool), VaultError>,
    ) -> Result<T, VaultError> {
        let _process = self.writes.lock().map_err(|_| VaultError::Unavailable)?;
        let _file = provider_store::lock(&self.file).map_err(|_| VaultError::Unavailable)?;
        let mut rows = self.read()?;
        let (answer, changed) = change(&mut rows)?;
        if changed {
            let serialized = js::json_stringify(&V::Array(rows.into_values().collect()))
                .ok_or(VaultError::Unavailable)?;
            state_file::write_text_atomic(
                &self.file,
                &serialized,
                state_file::FILE_MODE,
                state_file::DIR_MODE,
            )
            .map_err(|_| VaultError::Unavailable)?;
        }
        Ok(answer)
    }

    fn audited<T>(
        &self,
        context: AuditContext<'_>,
        operation: &str,
        names: &[&str],
        run: impl FnOnce() -> Result<T, VaultError>,
    ) -> Result<T, VaultError> {
        let audit = self.audit.to_str().ok_or(VaultError::Unavailable)?;
        let started = Instant::now();
        let mut fields = json!({
            "operation": operation, "phase": "started", "source": context.source,
            "sessionId": context.session_id, "turnId": context.turn_id, "taskId": context.task_id,
            "names": names,
        });
        let receipt = secret_audit::record(audit, &fields.to_string())
            .map_err(|_| VaultError::Unavailable)?;
        let receipt: serde_json::Value =
            serde_json::from_str(&receipt).map_err(|_| VaultError::Unavailable)?;
        let result = run();
        fields["phase"] = json!("completed");
        fields["callId"] = receipt["callId"].clone();
        fields["durationMs"] = json!(started.elapsed().as_millis() as u64);
        fields["failed"] = json!(result.is_err());
        secret_audit::record(audit, &fields.to_string()).map_err(|_| VaultError::Unavailable)?;
        result
    }

    pub fn list(&self, context: AuditContext<'_>) -> Result<V, VaultError> {
        self.audited(context, "list", &[], || {
            let mut rows = Vec::new();
            for (name, row) in self.read()? {
                let metadata = vault_metadata::project(&row, &name);
                rows.push((name, metadata));
            }
            Ok(vault_metadata::sorted(rows))
        })
    }

    pub fn upsert(
        &self,
        context: AuditContext<'_>,
        input: Upsert<'_>,
    ) -> Result<(V, bool), VaultError> {
        let name = input.name;
        if !valid_name(name) {
            return Err(VaultError::InvalidName);
        }
        if input.value.is_empty() || input.value.len() > MAX_VALUE {
            return Err(VaultError::InvalidValue);
        }
        self.audited(context, "upsert", &[name], || {
            self.write(|rows| {
                let existing = rows.get(name);
                let created = existing.is_none();
                if created && rows.len() >= MAX_ENTRIES {
                    return Err(VaultError::Full);
                }
                let now = V::from(Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true));
                let created_at = existing
                    .and_then(|row| row.get("createdAt"))
                    .filter(|value| js::truthy(value))
                    .cloned()
                    .unwrap_or_else(|| now.clone());
                let description = input
                    .description
                    .map(|desc| V::String(desc.trim().truncate_units(500)))
                    .or_else(|| existing.and_then(|row| row.get("description")).cloned())
                    .unwrap_or_else(|| V::from(""));
                let mut row = V::object(vec![
                    ("name", V::from(name)),
                    ("value", V::String(input.value.clone())),
                    ("description", description),
                    (
                        "source",
                        V::String(JsString::from(input.source).truncate_units(64)),
                    ),
                    ("createdAt", created_at),
                    ("updatedAt", now),
                ]);
                if let Some(by) = input.updated_by {
                    quota_guard::set(&mut row, "updatedBy", V::String(by.truncate_units(128)));
                }
                let metadata = vault_metadata::project(&row, name);
                rows.insert(name.to_owned(), row);
                Ok(((metadata, created), true))
            })
        })
    }

    pub fn rename(&self, context: AuditContext<'_>, name: &str, to: &str) -> Result<V, VaultError> {
        if !valid_name(to) {
            return Err(VaultError::InvalidName);
        }
        self.audited(context, "rename", &[name, to], || {
            self.write(|rows| {
                let entry = rows.get(name).ok_or(VaultError::Missing)?;
                if name == to {
                    return Ok((vault_metadata::project(entry, name), false));
                }
                if rows.contains_key(to) {
                    return Err(VaultError::Exists);
                }
                let mut entry = rows.shift_remove(name).ok_or(VaultError::Missing)?;
                quota_guard::set(&mut entry, "name", V::from(to));
                let now = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
                quota_guard::set(&mut entry, "updatedAt", V::from(now));
                let metadata = vault_metadata::project(&entry, to);
                rows.insert(to.to_owned(), entry);
                Ok((metadata, true))
            })
        })
    }

    pub fn remove(&self, context: AuditContext<'_>, name: &str) -> Result<(), VaultError> {
        self.audited(context, "remove", &[name], || {
            self.write(|rows| {
                rows.shift_remove(name).ok_or(VaultError::Missing)?;
                Ok(((), true))
            })
        })
    }

    pub fn reveal(&self, context: AuditContext<'_>, name: &str) -> Result<JsString, VaultError> {
        if !vault_metadata::legacy_name(name) {
            return Err(VaultError::Missing);
        }
        self.audited(context, "reveal", &[name], || {
            match self.read()?.get(name).and_then(|entry| entry.get("value")) {
                Some(V::String(value)) => Ok(value.clone()),
                _ => Err(VaultError::Missing),
            }
        })
    }

    /// Resolve the execution inputs from one snapshot. The capability owner
    /// records the enclosing execution's outcome with `secret_audit`.
    pub fn resolve(
        &self,
        context: AuditContext<'_>,
        names: &[String],
    ) -> Result<Vec<(String, JsString)>, VaultError> {
        let names: Vec<_> = names.iter().map(String::as_str).collect();
        self.audited(context, "reveal", &names, || {
            let rows = self.read()?;
            names
                .iter()
                .map(|name| {
                    if !valid_name(name) {
                        return Err(VaultError::InvalidName);
                    }
                    match rows.get(*name).and_then(|entry| entry.get("value")) {
                        Some(V::String(value)) if !value.is_empty() => {
                            Ok(((*name).to_owned(), value.clone()))
                        }
                        _ => Err(VaultError::Missing),
                    }
                })
                .collect()
        })
    }
}

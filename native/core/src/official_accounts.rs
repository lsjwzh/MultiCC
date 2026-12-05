//! 官方账号目录与凭据存储；不读取全局 CLI 登录，不持有凭据缓存。
// Reuses the rich codex_home_fs `Failure` chain (see allow rationale there).
#![allow(clippy::result_large_err)]
use crate::{codex_home_fs::*, provider_credentials, provider_store};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub fn valid_id(id: &str) -> bool {
    id.len() == 16
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
pub fn account_path(root: &Path, id: &str, kind: &str) -> Result<PathBuf> {
    if !valid_id(id) {
        return Err(Failure::new(
            "OFFICIAL_ACCOUNT_ID_INVALID",
            "invalid official account id",
        ));
    }
    let relative = match kind {
        "codexDir" => PathBuf::from("codex").join(id),
        "codexAuthFile" => PathBuf::from("codex").join(id).join("auth.json"),
        "codexMetaFile" => PathBuf::from("codex").join(id).join("account.json"),
        "claudeHomeDir" => PathBuf::from("claude").join(format!("{id}.home")),
        _ => PathBuf::from("claude").join(format!("{id}.json")),
    };
    let target = absolute(&root.join(relative))?;
    let root = absolute(root)?;
    if !target.starts_with(&root) {
        return Err(Failure::new(
            "OFFICIAL_ACCOUNT_PATH_ESCAPE",
            "official account path escapes store root",
        ));
    }
    Ok(target)
}
pub fn ids(root: &Path, claude: bool) -> Vec<String> {
    let base = root.join(if claude { "claude" } else { "codex" });
    let Ok(entries) = fs::read_dir(base) else {
        return vec![];
    };
    let mut out = vec![];
    for e in entries {
        let Ok(e) = e else {
            return vec![];
        };
        let Ok(t) = e.file_type() else {
            return vec![];
        };
        if t.is_symlink() {
            continue;
        }
        let name = e.file_name().to_string_lossy().into_owned();
        let id = if claude && t.is_file() {
            name.strip_suffix(".json")
        } else if !claude && t.is_dir() {
            Some(name.as_str())
        } else {
            None
        };
        if let Some(id) = id.filter(|id| valid_id(id)) {
            out.push(id.into());
        }
    }
    out.sort();
    out
}
pub fn credential(
    file: &Path,
    operation: &str,
    data: Option<Value>,
    claude: bool,
    now: Option<Value>,
) -> std::result::Result<Value, String> {
    let mut input = json!({"operation":operation,"file":file.to_string_lossy()});
    if let Some(data) = data {
        input["data"] = data;
    }
    if claude {
        input["claude"] = json!(true);
    }
    if let Some(now) = now {
        input["now"] = now;
    }
    provider_credentials::run(&input)
}
pub fn rewritten_since(file: &Path, imported_at: f64) -> bool {
    imported_at.is_finite()
        && fs::metadata(file)
            .ok()
            .and_then(|m| m.modified().ok())
            .is_some_and(|m| millis(m) > imported_at + 2000.)
}
pub fn delete(root: &Path, id: &str, claude: bool) -> Result<()> {
    if claude {
        remove(&account_path(root, id, "claudeFile")?, false)?;
        remove(&account_path(root, id, "claudeHomeDir")?, true)
    } else {
        remove(&account_path(root, id, "codexDir")?, true)
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Vendor {
    Claude,
    Codex,
}

impl Vendor {
    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }

    pub fn provider_id(self, id: &str) -> String {
        if id == "global" {
            format!("{}-official", self.name())
        } else {
            format!("{}-official-{id}", self.name())
        }
    }

    pub fn file(self, root: &Path, id: &str) -> std::result::Result<PathBuf, String> {
        let kind = if self == Self::Claude {
            "claudeFile"
        } else {
            "codexAuthFile"
        };
        account_path(root, id, kind).map_err(|e| e.message)
    }

    fn metadata(self, root: &Path, id: &str) -> std::result::Result<PathBuf, String> {
        let kind = if self == Self::Claude {
            "claudeFile"
        } else {
            "codexMetaFile"
        };
        account_path(root, id, kind).map_err(|e| e.message)
    }

    pub fn ids(self, root: &Path) -> Vec<String> {
        ids(root, self == Self::Claude)
    }

    pub fn exists(self, root: &Path, id: &str) -> bool {
        let path = if self == Self::Claude {
            "claudeFile"
        } else {
            "codexDir"
        };
        account_path(root, id, path)
            .ok()
            .and_then(|path| fs::symlink_metadata(path).ok())
            .is_some_and(|m| {
                if self == Self::Claude {
                    m.is_file()
                } else {
                    m.is_dir()
                }
            })
    }

    pub fn create(self, root: &Path, label: &str) -> std::result::Result<String, String> {
        let id = random_hex(8).map_err(|e| e.message)?;
        let file = self.metadata(root, &id)?;
        if self == Self::Codex {
            private_dir(file.parent().expect("account directory")).map_err(|e| e.message)?;
        }
        let input = json!({"label":label,"createdAt":now_ms()});
        if let Err(error) = credential(&file, "writeJson", Some(input), self == Self::Claude, None)
        {
            let _ = delete(root, &id, self == Self::Claude);
            return Err(error);
        }
        Ok(id)
    }

    pub fn describe(self, root: &Path, id: &str, now: f64) -> Value {
        let read = |file: std::result::Result<PathBuf, String>| {
            file.ok()
                .and_then(|file| credential(&file, "readJson", None, false, None).ok())
                .unwrap_or(Value::Null)
        };
        let meta = read(self.metadata(root, id));
        let auth = if self == Self::Claude {
            meta.clone()
        } else {
            read(self.file(root, id))
        };
        let cli_copy = meta["source"] == "cli-import"
            && (self == Self::Claude
                || !self.file(root, id).ok().is_some_and(|f| {
                    parse_time(&meta["importedAt"]).is_some_and(|t| rewritten_since(&f, t))
                }));
        let mut result = json!({
            "id":id,"label":text(&meta["label"]),
            "createdAt":meta.get("createdAt").map(crate::js::serde::js_to_number)
                .filter(|n| n.is_finite() && *n != 0.0),
            "source":text(&meta["source"]),"cliCopy":cli_copy
        });
        let access = if self == Self::Claude {
            text(&auth["access_token"])
        } else {
            text(&auth["tokens"]["access_token"])
        };
        result["loggedIn"] = json!(!access.trim().is_empty());
        if access.trim().is_empty() {
            result["reason"] = json!(if auth.is_null() {
                "credential_unreadable"
            } else {
                "access_token_missing"
            });
            return result;
        }
        let expiry = if self == Self::Claude {
            result["email"] = json!(text(&auth["email"]));
            result["organizationName"] = json!(text(&auth["organization_name"]));
            result["hasRefreshToken"] = json!(!text(&auth["refresh_token"]).trim().is_empty());
            parse_time(&auth["expired"])
        } else {
            let id_token = text(&auth["tokens"]["id_token"]);
            let claims = provider_credentials::jwt(if id_token.is_empty() {
                access
            } else {
                id_token
            });
            result["email"] = json!(text(&claims["email"]));
            result["accountExternalId"] = json!(text(&auth["tokens"]["account_id"]));
            result["subscription"] = provider_credentials::codex_subscription(&auth);
            provider_credentials::jwt(access)["exp"]
                .as_f64()
                .map(|n| n * 1000.0)
        };
        result["expiresAt"] = json!(expiry);
        result["expired"] = json!(expiry.is_some_and(|time| time <= now));
        result
    }
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

fn parse_time(value: &Value) -> Option<f64> {
    value.as_f64().or_else(|| {
        chrono::DateTime::parse_from_rfc3339(value.as_str()?)
            .ok()
            .map(|date| date.timestamp_millis() as f64)
    })
}

pub fn selected(data_root: &Path, vendor: Vendor) -> std::result::Result<String, String> {
    let file = data_root.join("official-provider-selection.json");
    let selection = provider_store::read(&file)?.unwrap_or_else(|| json!({}));
    match selection.get(vendor.name()) {
        None | Some(Value::Null) => Ok("global".into()),
        Some(Value::String(id)) if id == "global" || valid_id(id) => Ok(id.clone()),
        _ => Err("OFFICIAL_ACCOUNT_ID_INVALID".into()),
    }
}

pub fn select(data_root: &Path, vendor: Vendor, id: &str) -> std::result::Result<(), String> {
    if id != "global" && !valid_id(id) {
        return Err("OFFICIAL_ACCOUNT_ID_INVALID".into());
    }
    let file = data_root.join("official-provider-selection.json");
    credential(
        &file,
        "patchJson",
        Some(json!({(vendor.name()):id})),
        false,
        None,
    )?;
    Ok(())
}

pub fn egress_binding(
    data_root: &Path,
    vendor: Vendor,
    id: &str,
) -> std::result::Result<Option<crate::egress_plugin::EgressBinding>, String> {
    let stored = provider_store::read(&data_root.join("providers.json"))?;
    let provider_id = vendor.provider_id(id);
    let records = provider_store::records(&stored)?;
    let binding = records
        .iter()
        .find(|row| row["appType"] == vendor.name() && row["id"] == provider_id)
        .and_then(|row| row.get("egressBinding"));
    crate::egress_plugin::parse_egress_binding(binding)
}

pub fn save_egress_binding(
    data_root: &Path,
    vendor: Vendor,
    id: &str,
    binding: Value,
) -> std::result::Result<(), String> {
    crate::egress_plugin::parse_egress_binding(Some(&binding))?;
    let file = data_root.join("providers.json");
    let _guard = provider_store::lock(&file)?;
    let previous = provider_store::read(&file)?;
    let mut records = provider_store::records(&previous)?;
    let provider_id = vendor.provider_id(id);
    let entry = records
        .iter_mut()
        .find(|r| r["appType"] == vendor.name() && r["id"] == provider_id);
    if let Some(entry) = entry {
        entry["egressBinding"] = binding;
    } else {
        records.push(json!({"appType":vendor.name(),"id":provider_id,"egressBinding":binding}));
    }
    let mut document = previous.unwrap_or(Value::Null);
    if document.is_object() {
        document["providers"] = json!(records);
    } else {
        document = json!(records);
    }
    provider_store::atomic_write(&file, &document)
}

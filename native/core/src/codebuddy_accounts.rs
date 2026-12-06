//! WorkBuddy (`codebuddy`) multi-account isolation store.
//!
//! WorkBuddy / CodeBuddy CLI natively honors `CODEBUDDY_CONFIG_DIR` for full
//! file-based isolation (credentials in `local_storage/entry_*.info`, settings,
//! MCP config, projects/sessions — no OS keychain dependency) and also supports
//! `CODEBUDDY_API_KEY` for API-key accounts.
//!
//! Layout:
//! ```text
//! <home>/.multicc/official-accounts/codebuddy/
//!     active.json          {"id":"<16 hex>"}
//!     <id>.json            {"id","label","authType":"oauth"|"api_key","apiKey"?,"source","createdAt","updatedAt"}
//!     <id>.config/         isolated CODEBUDDY_CONFIG_DIR (for authType == "oauth")
//! ```

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::account_subscription::{official_root, valid_account};
use crate::auth_runtime::now_ms;
use crate::codex_home_fs;
use crate::provider_store;

const CLI: &str = "codebuddy";
const ACTIVE_FILE: &str = "active.json";
const CONFIG_SUFFIX: &str = ".config";
const META_SUFFIX: &str = ".json";
const MAX_LABEL: usize = 64;
const DEFAULT_LABEL: &str = "WorkBuddy 账号";

pub const AUTH_OAUTH: &str = "oauth";
pub const AUTH_API_KEY: &str = "api_key";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedCodebuddyAccount {
    OAuth { config_dir: PathBuf },
    ApiKey { api_key: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountEnv {
    pub set: Vec<(String, String)>,
    pub unset: Vec<String>,
    pub redactions: Vec<String>,
}

pub fn accounts_root(home: &Path) -> PathBuf {
    official_root(home).join(CLI)
}

pub fn meta_path(home: &Path, id: &str) -> PathBuf {
    accounts_root(home).join(format!("{id}{META_SUFFIX}"))
}

pub fn config_dir_path(home: &Path, id: &str) -> PathBuf {
    accounts_root(home).join(format!("{id}{CONFIG_SUFFIX}"))
}

pub fn active_path(home: &Path) -> PathBuf {
    accounts_root(home).join(ACTIVE_FILE)
}

pub fn local_config_dir(home: &Path) -> PathBuf {
    home.join(".codebuddy")
}

fn clean_label(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| !matches!(*c, '\x00'..='\x1f' | '\x7f'))
        .collect();
    let trimmed = cleaned.trim();
    crate::js::JsString::from(trimmed)
        .slice_units(0, MAX_LABEL)
        .to_string_lossy()
}

pub fn validate_api_key(raw: &str) -> Result<String, &'static str> {
    let key = raw.trim().to_owned();
    if (8..=512).contains(&key.len()) && key.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
        Ok(key)
    } else {
        Err("API Key 格式无效（8–512 个可见字符，不能含空格）")
    }
}

fn key_hint(key: &str) -> String {
    if key.is_ascii() && key.len() >= 12 {
        format!("…{}", &key[key.len() - 4..])
    } else {
        String::new()
    }
}

fn read_meta(home: &Path, id: &str) -> Option<Value> {
    if !valid_account(id) {
        return None;
    }
    let path = meta_path(home, id);
    if !fs::symlink_metadata(&path).ok()?.is_file() {
        return None;
    }
    provider_store::read(&path)
        .ok()
        .flatten()
        .filter(Value::is_object)
}

pub fn has_account(home: &Path, id: &str) -> bool {
    read_meta(home, id).is_some()
}

pub fn active_id(home: &Path) -> Option<String> {
    let data = provider_store::read(&active_path(home)).ok().flatten()?;
    let id = data["id"].as_str()?.trim();
    (valid_account(id) && has_account(home, id)).then(|| id.to_owned())
}

pub fn set_active(home: &Path, id: Option<&str>) -> Result<(), String> {
    let root = accounts_root(home);
    ensure_private_dir(&root)?;
    let path = active_path(home);
    match id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(target) => {
            if !has_account(home, target) {
                return Err("WorkBuddy 账号不存在".into());
            }
            let _lock = provider_store::lock(&path)?;
            provider_store::atomic_write(&path, &json!({ "id": target }))
        }
        None => {
            let _lock = provider_store::lock(&path)?;
            match fs::remove_file(&path) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(e.to_string()),
            }
        }
    }
}

/// Inspect a `CODEBUDDY_CONFIG_DIR` for presence of saved login state without
/// ever exposing tokens or raw credential contents.
pub fn inspect_config_dir(dir: &Path) -> Value {
    let mut has_storage = false;
    let ls = dir.join("local_storage");
    if let Ok(entries) = fs::read_dir(&ls) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with("entry_")
                && name.ends_with(".info")
                && entry.metadata().is_ok_and(|m| m.is_file() && m.len() > 0)
            {
                has_storage = true;
                break;
            }
        }
    }
    let mut has_security = false;
    let sec = dir.join("security");
    if let Ok(entries) = fs::read_dir(&sec) {
        has_security = entries.flatten().next().is_some();
    }
    let user_state = provider_store::read(&dir.join("user-state.json"))
        .ok()
        .flatten()
        .unwrap_or(Value::Null);
    let user = ["email", "nickName", "nickname", "userName", "username", "name"]
        .into_iter()
        .find_map(|k| {
            user_state[k]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .map(str::to_owned);
    json!({
        "loggedIn": has_storage || has_security,
        "user": user,
    })
}

fn describe_account(home: &Path, id: &str, meta: &Value, active: Option<&str>) -> Value {
    let auth_type = meta["authType"]
        .as_str()
        .filter(|s| matches!(*s, AUTH_OAUTH | AUTH_API_KEY))
        .unwrap_or(AUTH_OAUTH);
    let label = meta["label"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_LABEL);
    let (logged_in, user, hint) = if auth_type == AUTH_API_KEY {
        let key = meta["apiKey"].as_str().unwrap_or("");
        (!key.trim().is_empty(), Value::Null, key_hint(key))
    } else {
        let status = inspect_config_dir(&config_dir_path(home, id));
        (
            status["loggedIn"] == true,
            status["user"].clone(),
            String::new(),
        )
    };
    json!({
        "id": id,
        "label": label,
        "authType": auth_type,
        "loggedIn": logged_in,
        "user": user,
        "keyHint": hint,
        "source": meta["source"].as_str().unwrap_or("created"),
        "createdAt": meta["createdAt"],
        "updatedAt": meta["updatedAt"],
        "active": active == Some(id),
    })
}

pub fn list_snapshot(home: &Path) -> Value {
    let active = active_id(home);
    let root = accounts_root(home);
    let mut rows = Vec::new();
    if let Ok(entries) = fs::read_dir(&root) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(id) = name
                .to_str()
                .and_then(|s| s.strip_suffix(META_SUFFIX))
                .filter(|id| valid_account(id))
            else {
                continue;
            };
            if let Some(meta) = read_meta(home, id) {
                rows.push(describe_account(home, id, &meta, active.as_deref()));
            }
        }
    }
    rows.sort_by_key(|row| row["createdAt"].as_f64().unwrap_or_default() as i64);
    let local = inspect_config_dir(&local_config_dir(home));
    json!({
        "ok": true,
        "accounts": rows,
        "active": active,
        "local": local,
    })
}

fn ensure_private_dir(path: &Path) -> Result<(), String> {
    fs::create_dir_all(path).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

fn copy_tree_private(src: &Path, dst: &Path) -> Result<(), String> {
    if !src.exists() {
        return Ok(());
    }
    ensure_private_dir(dst)?;
    for entry in fs::read_dir(src).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.ends_with(".tmp") {
            continue;
        }
        let from = entry.path();
        let to = dst.join(&name);
        let ft = entry.file_type().map_err(|e| e.to_string())?;
        if ft.is_dir() {
            copy_tree_private(&from, &to)?;
        } else if ft.is_file() {
            fs::copy(&from, &to).map_err(|e| e.to_string())?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&to, fs::Permissions::from_mode(0o600));
            }
        }
    }
    Ok(())
}

pub fn create_oauth_account(home: &Path, raw_label: &str) -> Result<Value, String> {
    let root = accounts_root(home);
    ensure_private_dir(&root)?;
    let id = codex_home_fs::random_hex(8).map_err(|e| e.message)?;
    let cfg_dir = config_dir_path(home, &id);
    ensure_private_dir(&cfg_dir)?;
    let label = clean_label(raw_label);
    let label = if label.is_empty() {
        format!("{DEFAULT_LABEL} {}", &id[..6])
    } else {
        label
    };
    let now = now_ms() as i64;
    let meta = json!({
        "id": id,
        "label": label,
        "authType": AUTH_OAUTH,
        "source": "created",
        "createdAt": now,
        "updatedAt": now,
    });
    let file = meta_path(home, &id);
    let _lock = provider_store::lock(&file)?;
    provider_store::atomic_write(&file, &meta)?;
    let active = active_id(home);
    Ok(describe_account(home, &id, &meta, active.as_deref()))
}

pub fn create_api_key_account(
    home: &Path,
    raw_label: &str,
    raw_api_key: &str,
) -> Result<Value, String> {
    let key = validate_api_key(raw_api_key).map_err(str::to_owned)?;
    let root = accounts_root(home);
    ensure_private_dir(&root)?;
    let id = codex_home_fs::random_hex(8).map_err(|e| e.message)?;
    let label = clean_label(raw_label);
    let label = if label.is_empty() {
        format!("{DEFAULT_LABEL} {}", &id[..6])
    } else {
        label
    };
    let now = now_ms() as i64;
    let meta = json!({
        "id": id,
        "label": label,
        "authType": AUTH_API_KEY,
        "apiKey": key,
        "source": "api-key",
        "createdAt": now,
        "updatedAt": now,
    });
    let file = meta_path(home, &id);
    let _lock = provider_store::lock(&file)?;
    provider_store::atomic_write(&file, &meta)?;
    let active = active_id(home);
    Ok(describe_account(home, &id, &meta, active.as_deref()))
}

pub fn import_local_account(home: &Path, raw_label: &str) -> Result<Value, String> {
    let src = local_config_dir(home);
    let local_status = inspect_config_dir(&src);
    if local_status["loggedIn"] != true {
        return Err("本机 ~/.codebuddy 尚未检测到 WorkBuddy 登录状态，请先完成登录".into());
    }
    let root = accounts_root(home);
    ensure_private_dir(&root)?;
    let id = codex_home_fs::random_hex(8).map_err(|e| e.message)?;
    let dst = config_dir_path(home, &id);
    ensure_private_dir(&dst)?;
    // Copy auth/storage/settings only; skip heavy transcripts/logs/traces/blobs.
    for sub in ["local_storage", "security"] {
        copy_tree_private(&src.join(sub), &dst.join(sub))?;
    }
    for file_name in ["settings.json", "user-state.json"] {
        let from = src.join(file_name);
        if from.is_file() {
            let to = dst.join(file_name);
            fs::copy(&from, &to).map_err(|e| e.to_string())?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&to, fs::Permissions::from_mode(0o600));
            }
        }
    }
    let label = clean_label(raw_label);
    let label = if label.is_empty() {
        local_status["user"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("本机导入 {}", &id[..6]))
    } else {
        label
    };
    let now = now_ms() as i64;
    let meta = json!({
        "id": id,
        "label": label,
        "authType": AUTH_OAUTH,
        "source": "local-import",
        "createdAt": now,
        "updatedAt": now,
    });
    let file = meta_path(home, &id);
    let _lock = provider_store::lock(&file)?;
    provider_store::atomic_write(&file, &meta)?;
    let active = active_id(home);
    Ok(describe_account(home, &id, &meta, active.as_deref()))
}

pub fn update_account(
    home: &Path,
    id: &str,
    raw_label: Option<&str>,
    raw_api_key: Option<&str>,
) -> Result<Value, String> {
    if !valid_account(id) {
        return Err("账号不存在".into());
    }
    let file = meta_path(home, id);
    let _lock = provider_store::lock(&file)?;
    let Some(mut meta) = read_meta(home, id) else {
        return Err("账号不存在".into());
    };
    if let Some(raw) = raw_label {
        let cleaned = clean_label(raw);
        if !cleaned.is_empty() {
            meta["label"] = json!(cleaned);
        }
    }
    if let Some(raw_key) = raw_api_key.filter(|s| !s.trim().is_empty()) {
        let key = validate_api_key(raw_key).map_err(str::to_owned)?;
        meta["authType"] = json!(AUTH_API_KEY);
        meta["apiKey"] = json!(key);
    }
    meta["updatedAt"] = json!(now_ms() as i64);
    provider_store::atomic_write(&file, &meta)?;
    let active = active_id(home);
    Ok(describe_account(home, id, &meta, active.as_deref()))
}

pub fn delete_account(home: &Path, id: &str) -> Result<(), String> {
    if !valid_account(id) || !has_account(home, id) {
        return Err("账号不存在".into());
    }
    if active_id(home).as_deref() == Some(id) {
        let _ = set_active(home, None);
    }
    let file = meta_path(home, id);
    let _lock = provider_store::lock(&file)?;
    match fs::remove_file(&file) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.to_string()),
    }
    let cfg_dir = config_dir_path(home, id);
    if cfg_dir.exists() {
        let _ = fs::remove_dir_all(&cfg_dir);
    }
    Ok(())
}

/// Resolve the effective account for a `codebuddy` chat turn.
///
/// - If `explicit_id` is provided: MUST exist (never silently fall back to local login).
/// - Otherwise: uses global `active_id` if configured, or `None` (default `~/.codebuddy`).
pub fn resolve_account(
    home: &Path,
    explicit_id: Option<&str>,
) -> Result<Option<ResolvedCodebuddyAccount>, String> {
    let target_id = match explicit_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(id) => Some((id.to_owned(), true)),
        None => active_id(home).map(|id| (id, false)),
    };
    let Some((id, explicit)) = target_id else {
        return Ok(None);
    };
    let Some(meta) = read_meta(home, &id) else {
        if explicit {
            return Err("所选 WorkBuddy 账户已不存在，请在运行配置里重新选择账户".into());
        }
        return Ok(None);
    };
    let auth_type = meta["authType"].as_str().unwrap_or(AUTH_OAUTH);
    if auth_type == AUTH_API_KEY {
        let key = meta["apiKey"]
            .as_str()
            .and_then(|k| validate_api_key(k).ok())
            .ok_or_else(|| "所选 WorkBuddy 账户缺少有效的 API Key，请重新配置".to_owned())?;
        return Ok(Some(ResolvedCodebuddyAccount::ApiKey { api_key: key }));
    }
    let dir = config_dir_path(home, &id);
    ensure_private_dir(&dir)?;
    Ok(Some(ResolvedCodebuddyAccount::OAuth { config_dir: dir }))
}

pub fn account_env(resolved: &ResolvedCodebuddyAccount) -> AccountEnv {
    match resolved {
        ResolvedCodebuddyAccount::OAuth { config_dir } => AccountEnv {
            set: vec![(
                "CODEBUDDY_CONFIG_DIR".into(),
                config_dir.to_string_lossy().into_owned(),
            )],
            unset: vec![
                "WORKBUDDY_CONFIG_DIR".into(),
                "CODEBUDDY_API_KEY".into(),
                "CODEBUDDY_AUTH_TOKEN".into(),
                "CODEBUDDY_AUTH_FILE_PATH".into(),
            ],
            redactions: Vec::new(),
        },
        ResolvedCodebuddyAccount::ApiKey { api_key } => AccountEnv {
            set: vec![("CODEBUDDY_API_KEY".into(), api_key.clone())],
            unset: vec![
                "CODEBUDDY_AUTH_TOKEN".into(),
                "CODEBUDDY_API_KEY_DISABLED".into(),
            ],
            redactions: vec![api_key.clone()],
        },
    }
}

/// Build `loginEnv` map for an isolated `codebuddy-login` PTY session.
pub fn login_env_for_account(home: &Path, id: Option<&str>) -> Result<(String, Value), String> {
    match id.map(str::trim).filter(|s| !s.is_empty() && *s != "local") {
        Some(acct_id) => {
            let Some(meta) = read_meta(home, acct_id) else {
                return Err("WorkBuddy 账号不存在".into());
            };
            if meta["authType"].as_str() == Some(AUTH_API_KEY) {
                return Err("API Key 类型账户无需终端登录".into());
            }
            let dir = config_dir_path(home, acct_id);
            ensure_private_dir(&dir)?;
            let name = meta["label"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or(acct_id);
            Ok((
                format!("WorkBuddy 登录 · {name}"),
                json!({
                    "CODEBUDDY_CONFIG_DIR": dir.to_string_lossy(),
                    "WORKBUDDY_CONFIG_DIR": Value::Null,
                    "CODEBUDDY_API_KEY": Value::Null,
                    "CODEBUDDY_AUTH_TOKEN": Value::Null,
                    "CODEBUDDY_AUTH_FILE_PATH": Value::Null,
                }),
            ))
        }
        None => Ok((
            "WorkBuddy 登录".to_owned(),
            json!({
                "CODEBUDDY_CONFIG_DIR": Value::Null,
                "WORKBUDDY_CONFIG_DIR": Value::Null,
                "CODEBUDDY_API_KEY": Value::Null,
                "CODEBUDDY_AUTH_TOKEN": Value::Null,
                "CODEBUDDY_AUTH_FILE_PATH": Value::Null,
            }),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_home(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "multicc-cb-acct-{tag}-{}",
            crate::random_id::random_uuid_v4().unwrap()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn oauth_and_api_key_lifecycle_and_isolation() {
        let home = temp_home("lifecycle");

        // 1) Create an isolated OAuth account
        let oauth = create_oauth_account(&home, "工作号").unwrap();
        let oauth_id = oauth["id"].as_str().unwrap().to_owned();
        assert_eq!(oauth["authType"], AUTH_OAUTH);
        assert_eq!(oauth["loggedIn"], false);
        assert!(config_dir_path(&home, &oauth_id).is_dir());

        // Simulate login writing local_storage entry
        let ls = config_dir_path(&home, &oauth_id).join("local_storage");
        fs::create_dir_all(&ls).unwrap();
        fs::write(ls.join("entry_deadbeef.info"), "opaque-session").unwrap();
        let snap = list_snapshot(&home);
        assert_eq!(snap["accounts"][0]["loggedIn"], true);

        // 2) Create an API-key account; DTO must never expose raw apiKey
        let key_acct = create_api_key_account(&home, "企业 Key", "cb-secret-key-9876").unwrap();
        let key_id = key_acct["id"].as_str().unwrap().to_owned();
        assert_eq!(key_acct["authType"], AUTH_API_KEY);
        assert_eq!(key_acct["loggedIn"], true);
        assert_eq!(key_acct["keyHint"], "…9876");
        assert!(key_acct.get("apiKey").is_none());

        // 3) Explicit resolution isolates both accounts concurrently
        let resolved_oauth = resolve_account(&home, Some(&oauth_id)).unwrap().unwrap();
        assert_eq!(
            resolved_oauth,
            ResolvedCodebuddyAccount::OAuth {
                config_dir: config_dir_path(&home, &oauth_id)
            }
        );
        let env_oauth = account_env(&resolved_oauth);
        assert!(env_oauth
            .set
            .iter()
            .any(|(k, v)| k == "CODEBUDDY_CONFIG_DIR" && v.ends_with(".config")));
        assert!(env_oauth.unset.iter().any(|k| k == "CODEBUDDY_API_KEY"));

        let resolved_key = resolve_account(&home, Some(&key_id)).unwrap().unwrap();
        assert_eq!(
            resolved_key,
            ResolvedCodebuddyAccount::ApiKey {
                api_key: "cb-secret-key-9876".into()
            }
        );
        let env_key = account_env(&resolved_key);
        assert_eq!(
            env_key.set,
            vec![("CODEBUDDY_API_KEY".into(), "cb-secret-key-9876".into())]
        );
        assert_eq!(env_key.redactions, vec!["cb-secret-key-9876".to_owned()]);

        // 4) Missing explicit account must error (no silent fallback)
        assert!(resolve_account(&home, Some("0000000000000000")).is_err());

        // 5) Activate global default & deactivate
        set_active(&home, Some(&oauth_id)).unwrap();
        assert_eq!(active_id(&home).as_deref(), Some(oauth_id.as_str()));
        assert_eq!(resolve_account(&home, None).unwrap(), Some(resolved_oauth));
        set_active(&home, None).unwrap();
        assert!(resolve_account(&home, None).unwrap().is_none());

        // 6) Delete removes meta & config dir
        delete_account(&home, &oauth_id).unwrap();
        assert!(!has_account(&home, &oauth_id));
        assert!(!config_dir_path(&home, &oauth_id).exists());

        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn import_local_copies_auth_without_transcripts() {
        let home = temp_home("import");
        let local = local_config_dir(&home);
        fs::create_dir_all(local.join("local_storage")).unwrap();
        fs::create_dir_all(local.join("projects/p1")).unwrap();
        fs::write(local.join("local_storage/entry_abc.info"), "session-bytes").unwrap();
        fs::write(local.join("projects/p1/old.jsonl"), "huge-history").unwrap();
        fs::write(local.join("user-state.json"), r#"{"nickName":"Alice"}"#).unwrap();

        let imported = import_local_account(&home, "").unwrap();
        let id = imported["id"].as_str().unwrap();
        assert_eq!(imported["loggedIn"], true);
        assert_eq!(imported["label"], "Alice");
        assert!(config_dir_path(&home, id)
            .join("local_storage/entry_abc.info")
            .is_file());
        assert!(!config_dir_path(&home, id).join("projects").exists());

        let _ = fs::remove_dir_all(&home);
    }
}

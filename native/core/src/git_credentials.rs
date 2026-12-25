//! Dedicated encrypted multi-host Git remote credential store.
//!
//! Stored separately from `secrets.json` so Git push tokens are NEVER injected
//! into AI agent subprocess environments. Encrypted at rest with AES-256-GCM
//! using a per-installation 256-bit key (`git-credentials.key`, `0o600` on Unix).
//!
//! Git push authentication is strictly separated from Git commit identity
//! (`user.name` / `user.email`).

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::Mutex,
};

use aes_gcm::{
    aead::{Aead, KeyInit},
    Aes256Gcm, Nonce,
};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use chrono::{SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::git_remote;

const STORE_FILE: &str = "git-credentials.enc.json";
const KEY_FILE: &str = "git-credentials.key";
const OAUTH_CONFIG_FILE: &str = "git-oauth-config.json";
const MAX_CREDENTIALS: usize = 100;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredGitCredential {
    pub origin_key: String,
    pub host: String,
    pub scheme: String,
    pub port: Option<u16>,
    pub provider: String,
    pub provider_label: String,
    pub username: String,
    pub token: String,
    #[serde(default = "default_auth_type")]
    pub auth_type: String,
    #[serde(default)]
    pub account_login: Option<String>,
    #[serde(default)]
    pub note: String,
    pub created_at: String,
    pub updated_at: String,
}

fn default_auth_type() -> String {
    "token".into()
}

impl StoredGitCredential {
    /// Metadata-only JSON safe to send to Web / App clients. Never includes `token`.
    pub fn to_public_json(&self) -> Value {
        let provider_meta = git_remote::detect_provider(&self.host, &self.scheme, self.port);
        json!({
            "id": self.origin_key,
            "originKey": self.origin_key,
            "host": self.host,
            "scheme": self.scheme,
            "port": self.port,
            "provider": self.provider,
            "providerLabel": self.provider_label,
            "username": self.username,
            "authType": self.auth_type,
            "accountLogin": self.account_login,
            "note": self.note,
            "supportsRepoCreate": provider_meta.supports_repo_create,
            "createdAt": self.created_at,
            "updatedAt": self.updated_at,
        })
    }
}

#[derive(Clone, Debug)]
pub struct UpsertGitCredential {
    pub origin_or_url: String,
    pub username: String,
    pub token: String,
    pub auth_type: String,
    pub account_login: Option<String>,
    pub note: String,
}

#[derive(Serialize, Deserialize)]
struct EncryptedEnvelope {
    version: u8,
    nonce: String,
    ciphertext: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitOAuthConfig {
    #[serde(default)]
    pub github_client_id: Option<String>,
}

pub struct GitCredentialStore {
    root: PathBuf,
    lock: Mutex<()>,
}

impl GitCredentialStore {
    pub fn new(data_root: &Path) -> Self {
        Self {
            root: data_root.to_owned(),
            lock: Mutex::new(()),
        }
    }

    fn store_path(&self) -> PathBuf {
        self.root.join(STORE_FILE)
    }

    fn key_path(&self) -> PathBuf {
        self.root.join(KEY_FILE)
    }

    fn oauth_config_path(&self) -> PathBuf {
        self.root.join(OAUTH_CONFIG_FILE)
    }

    fn ensure_key(&self) -> Result<[u8; 32], String> {
        let path = self.key_path();
        if let Ok(raw) = fs::read(&path) {
            if let Ok(text) = std::str::from_utf8(&raw) {
                if let Ok(decoded) = B64.decode(text.trim()) {
                    if decoded.len() == 32 {
                        let mut key = [0u8; 32];
                        key.copy_from_slice(&decoded);
                        return Ok(key);
                    }
                }
            }
            if raw.len() == 32 {
                let mut key = [0u8; 32];
                key.copy_from_slice(&raw);
                return Ok(key);
            }
            return Err("git credential key file is corrupted".into());
        }
        let mut key = [0u8; 32];
        getrandom::fill(&mut key)
            .map_err(|err| format!("failed to generate encryption key: {err}"))?;
        let encoded = B64.encode(key);
        write_private_file(&path, encoded.as_bytes())?;
        Ok(key)
    }

    fn load_locked(&self) -> Result<Vec<StoredGitCredential>, String> {
        let path = self.store_path();
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(format!("failed to read git credentials: {err}")),
        };
        let env: EncryptedEnvelope = serde_json::from_slice(&bytes)
            .map_err(|_| "git credentials store format is invalid".to_owned())?;
        if env.version != 1 {
            return Err("unsupported git credentials store version".into());
        }
        let key = self.ensure_key()?;
        let nonce_bytes = B64
            .decode(env.nonce.trim())
            .map_err(|_| "invalid nonce in git credentials store".to_owned())?;
        if nonce_bytes.len() != 12 {
            return Err("invalid nonce length in git credentials store".into());
        }
        let ciphertext = B64
            .decode(env.ciphertext.trim())
            .map_err(|_| "invalid ciphertext in git credentials store".to_owned())?;
        let cipher = Aes256Gcm::new_from_slice(&key)
            .map_err(|_| "failed to initialize credential cipher".to_owned())?;
        let plaintext = cipher
            .decrypt(Nonce::from_slice(&nonce_bytes), ciphertext.as_ref())
            .map_err(|_| "failed to decrypt git credentials store".to_owned())?;
        serde_json::from_slice(&plaintext)
            .map_err(|_| "failed to parse decrypted git credentials".to_owned())
    }

    fn save_locked(&self, entries: &[StoredGitCredential]) -> Result<(), String> {
        let key = self.ensure_key()?;
        let plaintext = serde_json::to_vec(entries)
            .map_err(|err| format!("failed to serialize git credentials: {err}"))?;
        let mut nonce_bytes = [0u8; 12];
        getrandom::fill(&mut nonce_bytes)
            .map_err(|err| format!("failed to generate nonce: {err}"))?;
        let cipher = Aes256Gcm::new_from_slice(&key)
            .map_err(|_| "failed to initialize credential cipher".to_owned())?;
        let ciphertext = cipher
            .encrypt(Nonce::from_slice(&nonce_bytes), plaintext.as_ref())
            .map_err(|_| "failed to encrypt git credentials".to_owned())?;
        let env = EncryptedEnvelope {
            version: 1,
            nonce: B64.encode(nonce_bytes),
            ciphertext: B64.encode(ciphertext),
        };
        let body = serde_json::to_vec_pretty(&env)
            .map_err(|err| format!("failed to encode credential envelope: {err}"))?;
        write_private_file(&self.store_path(), &body)
    }

    pub fn list_public(&self) -> Result<Vec<Value>, String> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let entries = self.load_locked()?;
        Ok(entries
            .iter()
            .map(StoredGitCredential::to_public_json)
            .collect())
    }

    pub fn find_by_origin(&self, origin_key: &str) -> Result<Option<StoredGitCredential>, String> {
        let normalized = git_remote::normalize_http_origin(origin_key)
            .map(|(k, _, _, _)| k)
            .unwrap_or_else(|_| origin_key.trim().to_ascii_lowercase());
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let entries = self.load_locked()?;
        Ok(entries
            .into_iter()
            .find(|entry| entry.origin_key == normalized))
    }

    pub fn find_for_remote_url(
        &self,
        raw_url: &str,
    ) -> Result<Option<StoredGitCredential>, String> {
        let info = git_remote::parse_remote_url("origin", raw_url);
        let Some(origin_key) = info.origin_key else {
            return Ok(None);
        };
        self.find_by_origin(&origin_key)
    }

    pub fn upsert(&self, input: UpsertGitCredential) -> Result<Value, String> {
        let (origin_key, scheme, host, port) =
            git_remote::normalize_http_origin(&input.origin_or_url)?;
        let token = input.token.trim().to_owned();
        if token.is_empty() {
            return Err("请填写访问令牌（Token）或密码".into());
        }
        if token.len() > 8192 {
            return Err("访问令牌长度超过限制".into());
        }
        let provider = git_remote::detect_provider(&host, &scheme, port);
        let mut username = input.username.trim().to_owned();
        if username.is_empty() {
            if let Some(default_user) = provider.default_username.as_deref() {
                username = default_user.to_owned();
            } else if let Some(login) = input.account_login.as_deref().filter(|s| !s.is_empty()) {
                username = login.to_owned();
            } else {
                return Err(format!("请填写 {} 的用户名", provider.label));
            }
        }
        let now = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut entries = self.load_locked()?;
        let note = input.note.trim().chars().take(200).collect::<String>();
        let auth_type = if input.auth_type == "oauth_device" {
            "oauth_device".to_owned()
        } else {
            "token".to_owned()
        };
        if let Some(existing) = entries.iter_mut().find(|e| e.origin_key == origin_key) {
            existing.username = username;
            existing.token = token;
            existing.auth_type = auth_type;
            if input.account_login.is_some() {
                existing.account_login = input.account_login;
            }
            if !note.is_empty() {
                existing.note = note;
            }
            existing.provider = provider.id;
            existing.provider_label = provider.label;
            existing.updated_at = now;
            let public = existing.to_public_json();
            self.save_locked(&entries)?;
            return Ok(public);
        }
        if entries.len() >= MAX_CREDENTIALS {
            return Err("已保存的 Git 凭据数量已达上限".into());
        }
        let record = StoredGitCredential {
            origin_key,
            host,
            scheme,
            port,
            provider: provider.id,
            provider_label: provider.label,
            username,
            token,
            auth_type,
            account_login: input.account_login,
            note,
            created_at: now.clone(),
            updated_at: now,
        };
        let public = record.to_public_json();
        entries.push(record);
        self.save_locked(&entries)?;
        Ok(public)
    }

    pub fn delete(&self, origin_key: &str) -> Result<bool, String> {
        let normalized = git_remote::normalize_http_origin(origin_key)
            .map(|(k, _, _, _)| k)
            .unwrap_or_else(|_| origin_key.trim().to_ascii_lowercase());
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut entries = self.load_locked()?;
        let before = entries.len();
        entries.retain(|e| e.origin_key != normalized);
        let removed = entries.len() < before;
        if removed {
            self.save_locked(&entries)?;
        }
        Ok(removed)
    }

    /// Resolve effective GitHub OAuth Device Flow `client_id` from environment or saved config.
    pub fn github_oauth_client_id(&self) -> Option<String> {
        if let Ok(env_id) = std::env::var("MULTICC_GITHUB_OAUTH_CLIENT_ID") {
            let trimmed = env_id.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let bytes = fs::read(self.oauth_config_path()).ok()?;
        let config: GitOAuthConfig = serde_json::from_slice(&bytes).ok()?;
        config
            .github_client_id
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    }

    pub fn save_github_oauth_client_id(
        &self,
        client_id: Option<&str>,
    ) -> Result<Option<String>, String> {
        let cleaned = client_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if let Some(ref id) = cleaned {
            if id.len() > 128 || id.chars().any(|c| c.is_whitespace() || c.is_control()) {
                return Err("GitHub OAuth Client ID 格式无效".into());
            }
        }
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let config = GitOAuthConfig {
            github_client_id: cleaned.clone(),
        };
        let body = serde_json::to_vec_pretty(&config)
            .map_err(|err| format!("failed to encode oauth config: {err}"))?;
        write_private_file(&self.oauth_config_path(), &body)?;
        Ok(cleaned)
    }
}

fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|err| format!("failed to create dir: {err}"))?;
    }
    let mut suffix = [0u8; 8];
    let _ = getrandom::fill(&mut suffix);
    let tmp = path.with_extension(format!(
        "tmp.{}",
        suffix
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    ));
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|err| format!("failed to open temp file: {err}"))?;
        file.write_all(bytes)
            .map_err(|err| format!("failed to write temp file: {err}"))?;
        file.sync_all()
            .map_err(|err| format!("failed to sync temp file: {err}"))?;
    }
    #[cfg(not(unix))]
    {
        fs::write(&tmp, bytes).map_err(|err| format!("failed to write temp file: {err}"))?;
    }
    fs::rename(&tmp, path).map_err(|err| {
        let _ = fs::remove_file(&tmp);
        format!("failed to replace credential file: {err}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let mut r = [0u8; 6];
        let _ = getrandom::fill(&mut r);
        let hex: String = r.iter().map(|b| format!("{b:02x}")).collect();
        let dir = std::env::temp_dir().join(format!("multicc-git-cred-{tag}-{hex}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn roundtrips_encrypted_multi_host_credentials_without_exposing_tokens() {
        let dir = temp_dir("roundtrip");
        let store = GitCredentialStore::new(&dir);

        let gh = store
            .upsert(UpsertGitCredential {
                origin_or_url: "https://github.com/acme/demo.git".into(),
                username: String::new(),
                token: "ghp_super_secret_token".into(),
                auth_type: "token".into(),
                account_login: Some("alice".into()),
                note: "Work".into(),
            })
            .unwrap();
        assert_eq!(gh["originKey"], "https://github.com");
        assert_eq!(gh["username"], "x-access-token");
        assert!(gh.get("token").is_none());

        let custom = store
            .upsert(UpsertGitCredential {
                origin_or_url: "http://192.168.1.9:3000/team/app.git".into(),
                username: "devuser".into(),
                token: "gitea_tok_999".into(),
                auth_type: "token".into(),
                account_login: None,
                note: "LAN Gitea".into(),
            })
            .unwrap();
        assert_eq!(custom["originKey"], "http://192.168.1.9:3000");
        assert_eq!(custom["provider"], "custom");
        assert!(custom.get("token").is_none());

        // Stored file on disk must be encrypted (plaintext tokens must not appear).
        let raw_file = fs::read_to_string(dir.join(STORE_FILE)).unwrap();
        assert!(!raw_file.contains("ghp_super_secret_token"));
        assert!(!raw_file.contains("gitea_tok_999"));

        let list = store.list_public().unwrap();
        assert_eq!(list.len(), 2);
        assert!(list.iter().all(|item| item.get("token").is_none()));

        let found = store
            .find_for_remote_url("https://github.com/other/repo.git")
            .unwrap()
            .unwrap();
        assert_eq!(found.token, "ghp_super_secret_token");

        assert!(store.delete("https://github.com").unwrap());
        assert!(!store.delete("https://github.com").unwrap());
        assert_eq!(store.list_public().unwrap().len(), 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn requires_username_for_providers_without_default() {
        let dir = temp_dir("user-req");
        let store = GitCredentialStore::new(&dir);
        let err = store
            .upsert(UpsertGitCredential {
                origin_or_url: "https://gitee.com".into(),
                username: String::new(),
                token: "tok123".into(),
                auth_type: "token".into(),
                account_login: None,
                note: String::new(),
            })
            .unwrap_err();
        assert!(err.contains("用户名"));
        let _ = fs::remove_dir_all(&dir);
    }
}

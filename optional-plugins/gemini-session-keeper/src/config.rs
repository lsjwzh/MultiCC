use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use url::Url;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Config {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub profile_dir: String,
    #[serde(default = "default_chrome_path")]
    pub chrome_path: String,
    #[serde(default)]
    pub chrome_args: Vec<String>,
    #[serde(default)]
    pub headless: bool,
    #[serde(default = "default_target_url")]
    pub target_url: String,
    #[serde(default)]
    pub cookie_host: String,
    #[serde(default = "default_server")]
    pub server: String,
    #[serde(default)]
    pub env_file: String,
    #[serde(default)]
    pub admin_token: String,
    #[serde(default = "default_label")]
    pub label: String,
    #[serde(default)]
    pub authuser: u32,
    #[serde(default = "default_poll_secs")]
    pub poll_secs: u64,
    #[serde(default = "default_min_push_secs")]
    pub min_push_secs: u64,
    #[serde(default = "default_heartbeat_secs")]
    pub heartbeat_secs: u64,
    #[serde(default = "default_stale_secs")]
    pub stale_secs: u64,
    #[serde(default = "default_true")]
    pub minimize: bool,
    #[serde(default = "default_failure_pause_secs")]
    pub failure_pause_secs: u64,
}

fn default_true() -> bool {
    true
}

fn default_chrome_path() -> String {
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome".to_string()
}

fn default_target_url() -> String {
    "https://gemini.google.com/app".to_string()
}

fn default_server() -> String {
    "http://127.0.0.1:8083".to_string()
}

fn default_label() -> String {
    "gemini-keeper".to_string()
}

fn default_poll_secs() -> u64 {
    15
}

fn default_min_push_secs() -> u64 {
    20
}

fn default_heartbeat_secs() -> u64 {
    600
}

fn default_stale_secs() -> u64 {
    900
}

fn default_failure_pause_secs() -> u64 {
    30
}

pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

pub fn default_data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("MULTICC_PLUGIN_DATA_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir);
    }
    home_dir()
        .join(".multicc")
        .join("plugins-data")
        .join(crate::PLUGIN_ID)
}

impl Config {
    pub fn default_for(data_dir: &Path) -> Self {
        let default_env = home_dir().join("gemini-web2api").join(".env");
        Self {
            enabled: true,
            profile_dir: data_dir.join("chrome-profile").to_string_lossy().to_string(),
            chrome_path: default_chrome_path(),
            chrome_args: Vec::new(),
            headless: false,
            target_url: default_target_url(),
            cookie_host: String::new(),
            server: default_server(),
            env_file: default_env.to_string_lossy().to_string(),
            admin_token: String::new(),
            label: default_label(),
            authuser: 0,
            poll_secs: default_poll_secs(),
            min_push_secs: default_min_push_secs(),
            heartbeat_secs: default_heartbeat_secs(),
            stale_secs: default_stale_secs(),
            minimize: true,
            failure_pause_secs: default_failure_pause_secs(),
        }
    }

    pub fn effective_profile_dir(&self, data_dir: &Path) -> PathBuf {
        let trimmed = self.profile_dir.trim();
        if trimmed.is_empty() {
            data_dir.join("chrome-profile")
        } else {
            PathBuf::from(trimmed)
        }
    }

    pub fn effective_cookie_host(&self) -> String {
        let trimmed = self.cookie_host.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
        Url::parse(&self.target_url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_string))
            .unwrap_or_else(|| "gemini.google.com".to_string())
    }

    pub fn normalized_server(&self) -> String {
        self.server.trim().trim_end_matches('/').to_string()
    }

    pub fn load(data_dir: &Path) -> Self {
        let path = data_dir.join("config.json");
        let mut cfg = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Config>(&bytes).ok())
            .unwrap_or_else(|| Config::default_for(data_dir));
        cfg.sanitize(data_dir);
        cfg
    }

    pub fn save(&self, data_dir: &Path) -> Result<(), String> {
        std::fs::create_dir_all(data_dir).map_err(|e| format!("创建数据目录失败：{e}"))?;
        let path = data_dir.join("config.json");
        let tmp = data_dir.join("config.json.tmp");
        let body = serde_json::to_string_pretty(self).map_err(|e| e.to_string())? + "\n";
        atomic_write_private(&tmp, &path, body.as_bytes())
    }

    pub fn sanitize(&mut self, data_dir: &Path) {
        if self.profile_dir.trim().is_empty() {
            self.profile_dir = data_dir.join("chrome-profile").to_string_lossy().to_string();
        }
        if self.chrome_path.trim().is_empty() {
            self.chrome_path = default_chrome_path();
        }
        if self.target_url.trim().is_empty() {
            self.target_url = default_target_url();
        }
        if self.server.trim().is_empty() {
            self.server = default_server();
        } else {
            self.server = self.normalized_server();
        }
        if self.label.trim().is_empty() {
            self.label = default_label();
        }
        self.poll_secs = self.poll_secs.clamp(5, 3600);
        self.min_push_secs = self.min_push_secs.clamp(5, 3600);
        self.heartbeat_secs = self.heartbeat_secs.clamp(60, 86400);
        self.stale_secs = self.stale_secs.clamp(120, 86400);
        self.failure_pause_secs = self.failure_pause_secs.min(600);
    }

    pub fn apply_patch(&mut self, patch: &Value, data_dir: &Path) -> Result<bool, String> {
        let Some(obj) = patch.as_object() else {
            return Err("配置更新必须是 JSON 对象".to_string());
        };
        let mut restart_chrome = false;
        if let Some(v) = obj.get("enabled").and_then(Value::as_bool) {
            self.enabled = v;
        }
        if let Some(v) = obj.get("profileDir").and_then(Value::as_str) {
            let next = v.trim().to_string();
            if next != self.profile_dir {
                self.profile_dir = next;
                restart_chrome = true;
            }
        }
        if let Some(v) = obj.get("chromePath").and_then(Value::as_str) {
            let next = v.trim().to_string();
            if next != self.chrome_path {
                self.chrome_path = next;
                restart_chrome = true;
            }
        }
        if let Some(arr) = obj.get("chromeArgs").and_then(Value::as_array) {
            let next: Vec<String> = arr
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
            if next != self.chrome_args {
                self.chrome_args = next;
                restart_chrome = true;
            }
        }
        if let Some(v) = obj.get("headless").and_then(Value::as_bool) {
            if v != self.headless {
                self.headless = v;
                restart_chrome = true;
            }
        }
        if let Some(v) = obj.get("targetUrl").and_then(Value::as_str) {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                Url::parse(trimmed).map_err(|_| format!("targetUrl 不是合法 URL：{trimmed}"))?;
                self.target_url = trimmed.to_string();
            }
        }
        if let Some(v) = obj.get("cookieHost").and_then(Value::as_str) {
            self.cookie_host = v.trim().to_string();
        }
        if let Some(v) = obj.get("server").and_then(Value::as_str) {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                Url::parse(trimmed).map_err(|_| format!("server 不是合法 URL：{trimmed}"))?;
                self.server = trimmed.trim_end_matches('/').to_string();
            }
        }
        if let Some(v) = obj.get("envFile").and_then(Value::as_str) {
            self.env_file = v.trim().to_string();
        }
        if let Some(v) = obj.get("adminToken").and_then(Value::as_str) {
            self.admin_token = v.trim().to_string();
        }
        if obj.get("clearAdminToken").and_then(Value::as_bool) == Some(true) {
            self.admin_token.clear();
        }
        if let Some(v) = obj.get("label").and_then(Value::as_str) {
            if !v.trim().is_empty() {
                self.label = v.trim().to_string();
            }
        }
        if let Some(v) = obj.get("authuser").and_then(Value::as_u64) {
            self.authuser = v.min(99) as u32;
        }
        if let Some(v) = obj.get("pollSecs").and_then(Value::as_u64) {
            self.poll_secs = v;
        }
        if let Some(v) = obj.get("minPushSecs").and_then(Value::as_u64) {
            self.min_push_secs = v;
        }
        if let Some(v) = obj.get("heartbeatSecs").and_then(Value::as_u64) {
            self.heartbeat_secs = v;
        }
        if let Some(v) = obj.get("staleSecs").and_then(Value::as_u64) {
            self.stale_secs = v;
        }
        if let Some(v) = obj.get("minimize").and_then(Value::as_bool) {
            self.minimize = v;
        }
        if let Some(v) = obj.get("failurePauseSecs").and_then(Value::as_u64) {
            self.failure_pause_secs = v;
        }
        self.sanitize(data_dir);
        Ok(restart_chrome)
    }

    pub fn redacted_json(&self) -> Value {
        json!({
            "enabled": self.enabled,
            "profileDir": self.profile_dir,
            "chromePath": self.chrome_path,
            "chromeArgs": self.chrome_args,
            "headless": self.headless,
            "targetUrl": self.target_url,
            "cookieHost": self.cookie_host,
            "effectiveCookieHost": self.effective_cookie_host(),
            "server": self.server,
            "envFile": self.env_file,
            "hasAdminToken": !self.admin_token.trim().is_empty(),
            "label": self.label,
            "authuser": self.authuser,
            "pollSecs": self.poll_secs,
            "minPushSecs": self.min_push_secs,
            "heartbeatSecs": self.heartbeat_secs,
            "staleSecs": self.stale_secs,
            "minimize": self.minimize,
            "failurePauseSecs": self.failure_pause_secs,
        })
    }
}

pub fn atomic_write_private(tmp: &Path, dest: &Path, bytes: &[u8]) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(tmp)
            .map_err(|e| format!("写入 {} 失败：{e}", tmp.display()))?;
        file.write_all(bytes)
            .map_err(|e| format!("写入 {} 失败：{e}", tmp.display()))?;
        file.sync_all().ok();
    }
    #[cfg(not(unix))]
    {
        std::fs::write(tmp, bytes).map_err(|e| format!("写入 {} 失败：{e}", tmp.display()))?;
    }
    std::fs::rename(tmp, dest).map_err(|e| format!("替换 {} 失败：{e}", dest.display()))
}

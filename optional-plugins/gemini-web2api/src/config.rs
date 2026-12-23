//! 监督者配置：容器名、镜像、数据卷、.env 路径、监听地址，以及对 keeper / 隔离插件的依赖声明。
//!
//! 本插件不保存任何密钥：ADMIN_TOKEN / API_KEY 每次调用前从 envFile 读（和 keeper 同一约定），
//! 这样 Web2API 换 token 不用改两处配置。插件间依赖没有声明式字段（网关 requires 白名单里没有），
//! 这里的 keeperPluginId / isolationIdentity 是运行时 peer 检查的目标，缺失时降级为告警而不是崩溃循环。

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub const DEFAULT_IMAGE: &str =
    "ghcr.io/zexadev/gemini-web2api-go:v4.37.0@sha256:530b1f2e43b8851e3a82f0d733fc0b902ac10b2cf22067bc642ec7f15b134701";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Config {
    /// 自动托管：容器没在跑就拉起（手动 stop 后保持停机，直到 start）。
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_container")]
    pub container_name: String,
    #[serde(default = "default_image")]
    pub image: String,
    #[serde(default = "default_volume")]
    pub volume: String,
    #[serde(default)]
    pub env_file: String,
    #[serde(default = "default_host")]
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u32,
    #[serde(default = "default_poll_secs")]
    pub poll_secs: u64,
    #[serde(default = "default_keeper_id")]
    pub keeper_plugin_id: String,
    #[serde(default = "default_keeper_label")]
    pub keeper_label: String,
    #[serde(default = "default_isolation_id")]
    pub isolation_plugin_id: String,
    /// 浏览器隔离身份 id；留空 = 不走隔离出口（直连，与现状一致）。
    #[serde(default)]
    pub isolation_identity: String,
    /// 留空 = 用环境变量 MULTICC_BASE_URL，再缺省 http://127.0.0.1:3000。
    #[serde(default)]
    pub base_url: String,
    /// 插件内置转发：开启后本进程在 forward_port 上监听（仅 127.0.0.1），把请求转发到 Web2API。
    #[serde(default)]
    pub forward_enabled: bool,
    #[serde(default = "default_forward_port")]
    pub forward_port: u32,
    /// 注册到 MultiCC 网关的服务路由名（/services/<forward_route>/）。
    #[serde(default = "default_forward_route")]
    pub forward_route: String,
}

fn default_true() -> bool {
    true
}
fn default_container() -> String {
    "gemini-web2api".to_string()
}
fn default_image() -> String {
    DEFAULT_IMAGE.to_string()
}
fn default_volume() -> String {
    "gemini-web2api-data".to_string()
}
fn default_host() -> String {
    "127.0.0.1".to_string()
}
fn default_port() -> u32 {
    8083
}
fn default_poll_secs() -> u64 {
    15
}
fn default_keeper_id() -> String {
    "gemini-session-keeper".to_string()
}
fn default_keeper_label() -> String {
    "gemini-keeper".to_string()
}
fn default_isolation_id() -> String {
    "chrome-proxy-launcher".to_string()
}
fn default_forward_port() -> u32 {
    18083
}
fn default_forward_route() -> String {
    "gemini-web2api".to_string()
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

/// `~/x` 展开为绝对路径，其余原样。
pub fn expand_tilde(path: &str) -> String {
    let trimmed = path.trim();
    if let Some(rest) = trimmed.strip_prefix("~/") {
        return home_dir().join(rest).to_string_lossy().to_string();
    }
    if trimmed == "~" {
        return home_dir().to_string_lossy().to_string();
    }
    trimmed.to_string()
}

impl Config {
    pub fn default_for(_data_dir: &Path) -> Self {
        Self {
            enabled: true,
            container_name: default_container(),
            image: default_image(),
            volume: default_volume(),
            env_file: home_dir()
                .join("gemini-web2api")
                .join(".env")
                .to_string_lossy()
                .to_string(),
            host: default_host(),
            port: default_port(),
            poll_secs: default_poll_secs(),
            keeper_plugin_id: default_keeper_id(),
            keeper_label: default_keeper_label(),
            isolation_plugin_id: default_isolation_id(),
            isolation_identity: String::new(),
            base_url: String::new(),
            forward_enabled: false,
            forward_port: default_forward_port(),
            forward_route: default_forward_route(),
        }
    }

    /// Web2API 的本机地址（灯塔/探活都走它）。
    pub fn service_base_url(&self) -> String {
        format!("http://{}:{}", self.host, self.port)
    }

    /// MultiCC 网关地址：配置 > 环境变量 > 默认 3000。
    pub fn effective_base_url(&self) -> String {
        let configured = self.base_url.trim().trim_end_matches('/');
        if !configured.is_empty() {
            return configured.to_string();
        }
        if let Some(env) = std::env::var_os("MULTICC_BASE_URL").filter(|v| !v.is_empty()) {
            return env.to_string_lossy().trim_end_matches('/').to_string();
        }
        "http://127.0.0.1:3000".to_string()
    }

    /// 本插件创建/绑定的代理池条目名（与管理面板里手建的代理区分开）。
    pub fn isolation_proxy_name(&self) -> String {
        format!("multicc-isolation-{}", self.isolation_identity.trim())
    }

    /// 插件转发监听地址（仅本机）：客户端直连这个端口即走插件转发。
    pub fn forward_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.forward_port)
    }

    /// 注册到网关的服务路由目标（同转发监听地址）。
    pub fn route_target(&self) -> String {
        self.forward_url()
    }

    /// 经网关访问 Web2API 转发的地址：<网关>/services/<路由名>/。
    pub fn route_url(&self) -> String {
        format!("{}/services/{}/", self.effective_base_url(), self.forward_route)
    }

    pub fn load(data_dir: &Path) -> Self {
        let path = data_dir.join("config.json");
        let mut cfg = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Config>(&bytes).ok())
            .unwrap_or_else(|| Config::default_for(data_dir));
        cfg.sanitize();
        cfg
    }

    pub fn save(&self, data_dir: &Path) -> Result<(), String> {
        std::fs::create_dir_all(data_dir).map_err(|e| format!("创建数据目录失败：{e}"))?;
        let path = data_dir.join("config.json");
        let tmp = data_dir.join("config.json.tmp");
        let body = serde_json::to_string_pretty(self).map_err(|e| e.to_string())? + "\n";
        atomic_write_private(&tmp, &path, body.as_bytes())
    }

    pub fn sanitize(&mut self) {
        if self.container_name.trim().is_empty() {
            self.container_name = default_container();
        }
        self.container_name = self.container_name.trim().to_string();
        if self.image.trim().is_empty() {
            self.image = default_image();
        }
        self.image = self.image.trim().to_string();
        if self.volume.trim().is_empty() {
            self.volume = default_volume();
        }
        self.volume = self.volume.trim().to_string();
        self.env_file = expand_tilde(&self.env_file);
        if self.env_file.is_empty() {
            self.env_file = home_dir()
                .join("gemini-web2api")
                .join(".env")
                .to_string_lossy()
                .to_string();
        }
        if self.host.trim().is_empty() {
            self.host = default_host();
        }
        self.host = self.host.trim().to_string();
        if self.port == 0 {
            self.port = default_port();
        }
        self.port = self.port.min(65535);
        self.poll_secs = self.poll_secs.clamp(5, 3600);
        if self.keeper_plugin_id.trim().is_empty() {
            self.keeper_plugin_id = default_keeper_id();
        }
        self.keeper_plugin_id = self.keeper_plugin_id.trim().to_string();
        if self.keeper_label.trim().is_empty() {
            self.keeper_label = default_keeper_label();
        }
        self.keeper_label = self.keeper_label.trim().to_string();
        if self.isolation_plugin_id.trim().is_empty() {
            self.isolation_plugin_id = default_isolation_id();
        }
        self.isolation_plugin_id = self.isolation_plugin_id.trim().to_string();
        self.isolation_identity = self.isolation_identity.trim().to_string();
        self.base_url = self.base_url.trim().trim_end_matches('/').to_string();
        if self.forward_port == 0 {
            self.forward_port = default_forward_port();
        }
        self.forward_port = self.forward_port.min(65535);
        if self.forward_port == self.port {
            self.forward_port = if self.port == 18083 { 18084 } else { 18083 };
        }
        let route = self.forward_route.trim().to_string();
        let route_ok = !route.is_empty()
            && route.len() <= 48
            && !route.starts_with('-')
            && route.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        self.forward_route = if route_ok { route } else { default_forward_route() };
    }

    pub fn apply_patch(&mut self, patch: &Value) -> Result<(), String> {
        let Some(obj) = patch.as_object() else {
            return Err("配置更新必须是 JSON 对象".to_string());
        };
        if let Some(v) = obj.get("enabled").and_then(Value::as_bool) {
            self.enabled = v;
        }
        if let Some(v) = obj.get("containerName").and_then(Value::as_str) {
            self.container_name = v.trim().to_string();
        }
        if let Some(v) = obj.get("image").and_then(Value::as_str) {
            self.image = v.trim().to_string();
        }
        if let Some(v) = obj.get("volume").and_then(Value::as_str) {
            self.volume = v.trim().to_string();
        }
        if let Some(v) = obj.get("envFile").and_then(Value::as_str) {
            self.env_file = v.trim().to_string();
        }
        if let Some(v) = obj.get("host").and_then(Value::as_str) {
            self.host = v.trim().to_string();
        }
        if let Some(v) = obj.get("port").and_then(Value::as_u64) {
            if v == 0 || v > 65535 {
                return Err("port 必须是 1 到 65535".to_string());
            }
            self.port = v as u32;
        }
        if let Some(v) = obj.get("pollSecs").and_then(Value::as_u64) {
            self.poll_secs = v;
        }
        if let Some(v) = obj.get("keeperPluginId").and_then(Value::as_str) {
            self.keeper_plugin_id = v.trim().to_string();
        }
        if let Some(v) = obj.get("keeperLabel").and_then(Value::as_str) {
            self.keeper_label = v.trim().to_string();
        }
        if let Some(v) = obj.get("isolationPluginId").and_then(Value::as_str) {
            self.isolation_plugin_id = v.trim().to_string();
        }
        if let Some(v) = obj.get("isolationIdentity").and_then(Value::as_str) {
            self.isolation_identity = v.trim().to_string();
        }
        if let Some(v) = obj.get("baseUrl").and_then(Value::as_str) {
            self.base_url = v.trim().to_string();
        }
        if let Some(v) = obj.get("forwardEnabled").and_then(Value::as_bool) {
            self.forward_enabled = v;
        }
        if let Some(v) = obj.get("forwardPort").and_then(Value::as_u64) {
            if v == 0 || v > 65535 {
                return Err("forwardPort 必须是 1 到 65535".to_string());
            }
            self.forward_port = v as u32;
        }
        if let Some(v) = obj.get("forwardRoute").and_then(Value::as_str) {
            self.forward_route = v.trim().to_string();
        }
        self.sanitize();
        Ok(())
    }

    /// 面板可见配置：不含任何密钥（本插件本来就不存密钥），附上 env 文件是否存在、网关实际地址。
    pub fn redacted_json(&self) -> Value {
        json!({
            "enabled": self.enabled,
            "containerName": self.container_name,
            "image": self.image,
            "volume": self.volume,
            "envFile": self.env_file,
            "envFilePresent": Path::new(&self.env_file).is_file(),
            "host": self.host,
            "port": self.port,
            "serviceBaseUrl": self.service_base_url(),
            "pollSecs": self.poll_secs,
            "keeperPluginId": self.keeper_plugin_id,
            "keeperLabel": self.keeper_label,
            "isolationPluginId": self.isolation_plugin_id,
            "isolationIdentity": self.isolation_identity,
            "isolationProxyName": if self.isolation_identity.is_empty() { Value::Null } else { json!(self.isolation_proxy_name()) },
            "baseUrl": self.base_url,
            "effectiveBaseUrl": self.effective_base_url(),
            "forwardEnabled": self.forward_enabled,
            "forwardPort": self.forward_port,
            "forwardRoute": self.forward_route,
            "forwardUrl": self.forward_url(),
            "routeUrl": self.route_url(),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_sanitize_and_patch() {
        let mut cfg = Config::default_for(Path::new("/tmp/x"));
        cfg.port = 0;
        cfg.env_file = "~/gemini-web2api/.env".to_string();
        cfg.sanitize();
        assert_eq!(cfg.port, 8083);
        assert!(cfg.env_file.starts_with('/'));
        assert!(!cfg.env_file.contains('~'));
        cfg.apply_patch(&json!({ "port": 18083, "isolationIdentity": "gapaw", "enabled": false }))
            .unwrap();
        assert_eq!(cfg.port, 18083);
        // 转发端口与 Web2API 端口撞在一起时 sanitize 会挪开。
        assert_ne!(cfg.forward_port, cfg.port);
        cfg.apply_patch(&json!({ "forwardEnabled": true, "forwardPort": 18090, "forwardRoute": "GeminiBad" }))
            .unwrap();
        assert!(cfg.forward_enabled);
        assert_eq!(cfg.forward_port, 18090);
        assert_eq!(cfg.forward_route, "gemini-web2api");
        assert_eq!(cfg.forward_url(), "http://127.0.0.1:18090");
        assert!(cfg.route_url().ends_with("/services/gemini-web2api/"));
        assert_eq!(cfg.apply_patch(&json!({ "forwardPort": 70000 })).unwrap_err(), "forwardPort 必须是 1 到 65535");
        assert_eq!(cfg.isolation_proxy_name(), "multicc-isolation-gapaw");
        assert_eq!(cfg.apply_patch(&json!({ "port": 70000 })).unwrap_err(), "port 必须是 1 到 65535");
        let shown = cfg.redacted_json();
        assert_eq!(shown["isolationProxyName"], "multicc-isolation-gapaw");
    }
}

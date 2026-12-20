//! wsUrl → 上游 actor。
//!
//! - **建连 single-flight**：actor 一创建就登记，等待审批期间后来的调用方都排进同
//!   一次建连。（先连后登记会让并发调用方各连一次 —— 关掉多余的那条也晚了，
//!   弹窗在建连时就已经弹出来了。）
//! - **弹窗风暴防护**：审批被拒或超时后，同一个 URL 在冷却期内直接拒绝，不再建连；
//!   冷却按次数加倍。调用方循环重试正是「刚点了拒绝又弹出来」的来源。调用方可以用
//!   `force` 绕过（用户刚说「我去点允许」时）。
//! - 只转发到本机 Chrome：网关替同一用户的任何本地程序建连，没有理由让它去连外网。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use crate::paths::{self, ChromeChannelCandidate, EXTENSION_BRIDGE_URL, LOOPBACK_PROBE_TIMEOUT};
use crate::upstream::{self, BrowserSink, BrowserStream, Cmd};

pub enum Outcome {
    /// Chrome 没在听 / 地址不对：没有弹窗，随时可以重试。
    Unreachable,
    /// 握手被拒或审批超时：冷却。
    Denied,
    /// 曾经就绪，后来断了（Chrome 退出或重启）。
    Closed,
}

#[derive(Debug)]
pub struct Refusal {
    pub code: &'static str,
    pub detail: String,
    pub retry_after_ms: Option<u64>,
}

impl Refusal {
    pub fn bad_request(detail: impl Into<String>) -> Self {
        Self {
            code: "bad-request",
            detail: detail.into(),
            retry_after_ms: None,
        }
    }

    pub fn body(&self) -> String {
        let mut body =
            serde_json::json!({ "ok": false, "error": self.code, "detail": self.detail });
        if let Some(ms) = self.retry_after_ms {
            body["retryAfterMs"] = ms.into();
        }
        body.to_string()
    }
}

pub struct Settings {
    pub connect_timeout: Duration,
    pub cooldown_base: Duration,
    pub cooldown_max: Duration,
    pub allow_remote: bool,
    /// macOS：等建连时委托 MultiCC Agent（`approve-cdp-dialog`）用辅助功能自动点掉「允许远程调试」弹窗；
    /// 点不掉仍走原来的「用户亲手点 / 超时退避」。MULTICC_CDP_AUTO_APPROVE=0 关掉。
    pub auto_approve: bool,
}

impl Settings {
    pub fn from_env() -> Self {
        let secs = |name: &str, default: u64| {
            std::env::var(name)
                .ok()
                .and_then(|v| v.trim().parse::<u64>().ok())
                .unwrap_or(default)
        };
        Self {
            connect_timeout: Duration::from_secs(
                secs("MULTICC_CDP_APPROVAL_TIMEOUT_SECS", 180).max(1),
            ),
            cooldown_base: Duration::from_secs(secs("MULTICC_CDP_COOLDOWN_SECS", 30)),
            cooldown_max: Duration::from_secs(600),
            allow_remote: std::env::var("MULTICC_CDP_ALLOW_REMOTE")
                .map(|v| v.trim() == "1")
                .unwrap_or(false),
            auto_approve: std::env::var("MULTICC_CDP_AUTO_APPROVE")
                .map(|v| v.trim() != "0")
                .unwrap_or(true),
        }
    }
}

#[derive(Debug, Clone)]
pub struct BridgeClientInfo {
    pub client: Option<String>,
    pub version: Option<String>,
    pub browser: Option<String>,
    pub extension_id: Option<String>,
    pub origin: Option<String>,
    pub user_agent: Option<String>,
    pub connected_at: u64,
}

impl BridgeClientInfo {
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "client": self.client,
            "version": self.version,
            "browser": self.browser,
            "extensionId": self.extension_id,
            "origin": self.origin,
            "userAgent": self.user_agent,
            "connectedAt": crate::log::format_utc(self.connected_at / 1000),
        })
    }
}

struct Entry {
    generation: u64,
    tx: mpsc::Sender<Cmd>,
}

struct BridgeState {
    generation: u64,
    info: BridgeClientInfo,
}

struct Cooldown {
    until: Instant,
    strikes: u32,
}

#[derive(Default)]
struct Inner {
    actors: HashMap<String, Entry>,
    cooldowns: HashMap<String, Cooldown>,
    bridge: Option<BridgeState>,
    next_generation: u64,
}

pub struct Pool {
    inner: Mutex<Inner>,
    settings: Settings,
}

impl Pool {
    pub fn new(settings: Settings) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(Inner::default()),
            settings,
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 登记由 Chrome MV3 扩展反向连入的 `/bridge/<token>` 上游。
    /// 若已有旧的 bridge 连接，优雅通知其关闭并用新 generation 原子替换。
    pub fn register_bridge(
        self: &Arc<Self>,
        sink: BrowserSink,
        stream: BrowserStream,
        info: BridgeClientInfo,
    ) -> mpsc::Sender<Cmd> {
        let key = EXTENSION_BRIDGE_URL.to_string();
        let mut inner = self.lock();
        if let Some(old) = inner.actors.get(&key) {
            let _ = old.tx.try_send(Cmd::UpstreamClosed(
                "replaced by a newer extension bridge connection".into(),
            ));
        }
        inner.next_generation += 1;
        let generation = inner.next_generation;
        let tx = upstream::spawn_connected(
            self.clone(),
            key.clone(),
            generation,
            key.clone(),
            sink,
            stream,
        );
        inner.actors.insert(
            key.clone(),
            Entry {
                generation,
                tx: tx.clone(),
            },
        );
        inner.bridge = Some(BridgeState { generation, info });
        inner.cooldowns.remove(&key);
        tx
    }

    pub fn bridge_connected(&self) -> bool {
        let inner = self.lock();
        inner.bridge.is_some()
            && inner
                .actors
                .get(EXTENSION_BRIDGE_URL)
                .is_some_and(|e| !e.tx.is_closed())
    }

    pub fn bridge_client_info(&self) -> Option<BridgeClientInfo> {
        let inner = self.lock();
        if inner
            .actors
            .get(EXTENSION_BRIDGE_URL)
            .is_some_and(|e| !e.tx.is_closed())
        {
            inner.bridge.as_ref().map(|b| b.info.clone())
        } else {
            None
        }
    }

    /// 取（或建）这个 URL 的 actor。
    pub fn handle(self: &Arc<Self>, url: &str, force: bool) -> Result<mpsc::Sender<Cmd>, Refusal> {
        validate(url, self.settings.allow_remote)?;
        let key = normalize(url);
        let mut inner = self.lock();
        if let Some(entry) = inner.actors.get(&key) {
            if !entry.tx.is_closed() {
                return Ok(entry.tx.clone());
            }
        }
        if key == EXTENSION_BRIDGE_URL {
            return Err(Refusal {
                code: "chrome_unavailable",
                detail: "no Chrome extension bridge is currently connected. Load extensions/multicc-cdp-bridge \
                         in chrome://extensions and connect it to multicc-cdpd's /bridge/<token> endpoint \
                         (run `multicc-cdpd status` to see port and token)."
                    .into(),
                retry_after_ms: None,
            });
        }
        if let Some(cooldown) = inner.cooldowns.get(&key) {
            let now = Instant::now();
            if cooldown.until > now && !force {
                return Err(Refusal {
                    code: "chrome_cooldown",
                    detail: "Chrome refused or ignored the last approval request for this browser. Not asking again yet, \
                             so the user is not flooded with dialogs; retry later, or pass force when the user is ready to click Allow."
                        .into(),
                    retry_after_ms: Some((cooldown.until - now).as_millis() as u64),
                });
            }
        }
        inner.next_generation += 1;
        let generation = inner.next_generation;
        let tx = upstream::spawn(
            self.clone(),
            key.clone(),
            generation,
            url.to_string(),
            self.settings.connect_timeout,
            self.settings.auto_approve,
        );
        inner.actors.insert(
            key,
            Entry {
                generation,
                tx: tx.clone(),
            },
        );
        Ok(tx)
    }

    pub fn allow_remote(&self) -> bool {
        self.settings.allow_remote
    }

    /// 已存在的 actor（不新建）：release / status 用。
    pub fn existing(&self, url: &str) -> Option<mpsc::Sender<Cmd>> {
        self.lock()
            .actors
            .get(&normalize(url))
            .map(|e| e.tx.clone())
    }

    pub fn actors(&self) -> Vec<mpsc::Sender<Cmd>> {
        self.lock().actors.values().map(|e| e.tx.clone()).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.lock().actors.is_empty()
    }

    pub fn finished(&self, key: &str, generation: u64, outcome: Outcome) {
        let mut inner = self.lock();
        if inner
            .actors
            .get(key)
            .is_some_and(|e| e.generation == generation)
        {
            inner.actors.remove(key);
        }
        if key == EXTENSION_BRIDGE_URL
            && inner
                .bridge
                .as_ref()
                .is_some_and(|b| b.generation == generation)
        {
            inner.bridge = None;
        }
        match outcome {
            Outcome::Denied => {
                let strikes = inner.cooldowns.get(key).map(|c| c.strikes + 1).unwrap_or(1);
                let wait = self
                    .settings
                    .cooldown_base
                    .saturating_mul(1u32 << (strikes - 1).min(10))
                    .min(self.settings.cooldown_max);
                crate::log!(
                    "[{key}] cooling down for {}s (strike {strikes})",
                    wait.as_secs()
                );
                inner.cooldowns.insert(
                    key.to_string(),
                    Cooldown {
                        until: Instant::now() + wait,
                        strikes,
                    },
                );
            }
            Outcome::Closed => {
                inner.cooldowns.remove(key);
            }
            Outcome::Unreachable => {}
        }
    }
}

fn normalize(url: &str) -> String {
    match url.split_once("://") {
        Some((scheme, rest)) => {
            let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
            format!(
                "{}://{}{}",
                scheme.to_ascii_lowercase(),
                authority.to_ascii_lowercase(),
                path
            )
        }
        None => url.to_string(),
    }
}

pub fn validate(url: &str, allow_remote: bool) -> Result<(), Refusal> {
    if normalize(url) == EXTENSION_BRIDGE_URL {
        return Ok(());
    }
    if let Some(path) = url.strip_prefix("pipe://") {
        #[cfg(not(unix))]
        let _ = path;
        #[cfg(unix)]
        {
            use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
            let meta = std::fs::symlink_metadata(path).map_err(|_| {
                Refusal::bad_request(
                    "browser control socket is unavailable; reopen the isolation instance",
                )
            })?;
            if std::path::Path::new(path).is_absolute()
                && meta.file_type().is_socket()
                && meta.uid() == unsafe { libc::geteuid() }
                && meta.permissions().mode() & 0o077 == 0
            {
                return Ok(());
            }
        }
        return Err(Refusal::bad_request(
            "browser control requires a private, current-user local socket",
        ));
    }
    let rest = url
        .strip_prefix("ws://")
        .or_else(|| url.strip_prefix("wss://"))
        .ok_or_else(|| Refusal::bad_request("wsUrl must be a ws:// URL"))?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return Err(Refusal::bad_request(format!(
            "unsupported wsUrl authority: {authority:?}"
        )));
    }
    let host = if authority.starts_with('[') {
        authority
            .split(']')
            .next()
            .map(|h| format!("{h}]"))
            .unwrap_or_default()
    } else {
        authority
            .rsplit_once(':')
            .map(|(h, _)| h)
            .unwrap_or(authority)
            .to_string()
    };
    let host = host.to_ascii_lowercase();
    let loopback = host == "localhost" || host == "[::1]" || host.starts_with("127.");
    if !loopback && !allow_remote {
        return Err(Refusal::bad_request(format!(
            "multicc-cdpd only relays to a Chrome on this machine (got {host}); set MULTICC_CDP_ALLOW_REMOTE=1 to allow others"
        )));
    }
    Ok(())
}

/// 调用方给 wsUrl，或给一个 DevToolsActivePort（Chrome 运行时开启调试时唯一的
/// 发现途径 —— 那种模式下 /json/version 不应答），或 `extension`/`bridge`/`auto`。
/// 后者每次现读，Chrome 重启后换了的 browser id 自然跟上。
pub fn resolve_url(ws_url: Option<&str>, active_port: Option<&str>) -> Result<String, Refusal> {
    resolve_url_with_bridge(ws_url, active_port, false)
}

pub fn resolve_url_with_bridge(
    ws_url: Option<&str>,
    active_port: Option<&str>,
    bridge_connected: bool,
) -> Result<String, Refusal> {
    if let Some(url) = ws_url.filter(|u| !u.trim().is_empty()) {
        return Ok(url.trim().to_string());
    }
    let Some(spec) = active_port.filter(|p| !p.trim().is_empty()) else {
        return Err(Refusal::bad_request("wsUrl or activePort is required"));
    };
    let spec = spec.trim();

    if paths::is_extension_alias(spec) {
        return Ok(EXTENSION_BRIDGE_URL.to_string());
    }

    if paths::is_auto_alias(spec) {
        let candidates = paths::chrome_channel_candidates();
        return resolve_auto_candidates(&candidates, bridge_connected);
    }

    let mut file = if let Some(channel_path) = paths::chrome_channel_path(spec) {
        channel_path
    } else {
        PathBuf::from(spec)
    };
    if file.is_dir() {
        file = file.join("DevToolsActivePort");
    }
    let raw = std::fs::read_to_string(&file).map_err(|error| Refusal {
        code: "chrome_unavailable",
        detail: paths::missing_active_port_diagnostic(spec, &file, &error),
        retry_after_ms: None,
    })?;
    paths::parse_active_port_endpoint(&raw)
        .map(|ep| ep.ws_url)
        .ok_or_else(|| {
            Refusal::bad_request(format!(
                "{} is not a DevToolsActivePort file",
                file.display()
            ))
        })
}

/// `activePort=auto` 解析逻辑：
/// 1. 依次扫描各 Chrome 渠道的 DevToolsActivePort，优先选出本机端口正在监听的活实例；
/// 2. 若无可达的原生 Chrome 调试端口，且 MV3 扩展桥已连接，则自动路由到 `extension://bridge`；
/// 3. 若均不可用，返回包含 Chrome 146+ 原生调试与扩展桥指引的清晰诊断。
pub fn resolve_auto_candidates(
    candidates: &[ChromeChannelCandidate],
    bridge_connected: bool,
) -> Result<String, Refusal> {
    let mut stale_notes = Vec::new();
    for candidate in candidates {
        let Ok(raw) = std::fs::read_to_string(&candidate.path) else {
            continue;
        };
        let Some(ep) = paths::parse_active_port_endpoint(&raw) else {
            stale_notes.push(format!("{} (invalid file)", candidate.channel));
            continue;
        };
        if paths::is_loopback_port_open(&ep.host, ep.port, LOOPBACK_PROBE_TIMEOUT) {
            return Ok(ep.ws_url);
        }
        stale_notes.push(format!(
            "{} (port {} not listening)",
            candidate.channel, ep.port
        ));
    }
    if bridge_connected {
        return Ok(EXTENSION_BRIDGE_URL.to_string());
    }
    let summary = if stale_notes.is_empty() {
        "no Chrome DevToolsActivePort file found in any standard browser channel".to_string()
    } else {
        format!(
            "found DevToolsActivePort but none are listening: {}",
            stale_notes.join(", ")
        )
    };
    Err(Refusal {
        code: "chrome_unavailable",
        detail: format!(
            "auto-connect failed ({summary}) and no Chrome extension bridge is connected. \
             Chrome 136+ blocks --remote-debugging-port on the default profile. \
             Enable native remote debugging in Chrome 144/146+ at chrome://inspect/#remote-debugging, \
             OR load extensions/multicc-cdp-bridge in chrome://extensions and connect it to multicc-cdpd."
        ),
        retry_after_ms: None,
    })
}

pub fn parse_active_port(raw: &str) -> Option<(u16, String)> {
    paths::parse_active_port(raw)
}

/// 用户日常 Chrome（默认 profile）的 DevToolsActivePort。
pub fn default_active_port_file() -> PathBuf {
    paths::default_active_port_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_local_chrome_is_relayed_by_default() {
        for ok in [
            "ws://127.0.0.1:9222/devtools/browser/x",
            "ws://localhost:1/x",
            "ws://[::1]:9222/x",
            "ws://127.0.0.2:9/x",
        ] {
            assert!(validate(ok, false).is_ok(), "{ok}");
        }
        for bad in [
            "ws://example.com:9222/x",
            "ws://10.0.0.1:9222/x",
            "ws://127.0.0.1@evil.com/x",
            "http://127.0.0.1:9222/x",
            "ws:///x",
        ] {
            assert!(validate(bad, false).is_err(), "{bad}");
        }
        assert!(validate("ws://10.0.0.1:9222/x", true).is_ok());
    }

    #[test]
    fn host_case_does_not_split_a_browser_into_two_upstreams() {
        assert_eq!(
            normalize("WS://LocalHost:9222/devtools/browser/AbC"),
            "ws://localhost:9222/devtools/browser/AbC"
        );
    }

    #[test]
    fn devtools_active_port_files_are_parsed_strictly() {
        assert_eq!(
            parse_active_port("58142\n/devtools/browser/abc\n"),
            Some((58142, "/devtools/browser/abc".into()))
        );
        assert_eq!(
            parse_active_port("58142\r\n/devtools/browser/abc"),
            Some((58142, "/devtools/browser/abc".into()))
        );
        assert_eq!(parse_active_port("0\n/devtools/browser/abc"), None);
        assert_eq!(parse_active_port("58142\n/json"), None);
        assert_eq!(parse_active_port(""), None);
    }

    #[test]
    fn an_explicit_ws_url_wins_and_a_missing_file_is_reported() {
        assert_eq!(
            resolve_url(Some(" ws://127.0.0.1:1/x "), Some("default")).unwrap(),
            "ws://127.0.0.1:1/x"
        );
        let error = resolve_url(None, Some("/nonexistent/DevToolsActivePort")).unwrap_err();
        assert_eq!(error.code, "chrome_unavailable");
        assert!(error.detail.contains("chrome://inspect/#remote-debugging"));
        assert_eq!(resolve_url(None, None).unwrap_err().code, "bad-request");
    }

    #[test]
    fn extension_alias_resolves_and_validates_locally() {
        assert_eq!(
            resolve_url_with_bridge(None, Some("extension"), false).unwrap(),
            EXTENSION_BRIDGE_URL
        );
        assert_eq!(
            resolve_url_with_bridge(None, Some("bridge"), false).unwrap(),
            EXTENSION_BRIDGE_URL
        );
        assert!(validate(EXTENSION_BRIDGE_URL, false).is_ok());
    }

    #[test]
    fn auto_resolution_prefers_live_chrome_then_falls_back_to_extension_bridge() {
        let dir =
            std::env::temp_dir().join(format!("multicc-cdpd-auto-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // Bind a closed port (stale file)
        let closed = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let dead_port = closed.local_addr().unwrap().port();
        drop(closed);
        let stale = dir.join("stale");
        std::fs::write(&stale, format!("{dead_port}\n/devtools/browser/stale\n")).unwrap();

        let only_stale = vec![ChromeChannelCandidate {
            channel: "default".into(),
            name: "Google Chrome".into(),
            path: stale.clone(),
        }];

        // Without bridge connected, auto fails with actionable diagnostic
        let err = resolve_auto_candidates(&only_stale, false).unwrap_err();
        assert_eq!(err.code, "chrome_unavailable");
        assert!(err.detail.contains("chrome://inspect/#remote-debugging"));
        assert!(err.detail.contains("extensions/multicc-cdp-bridge"));

        // With bridge connected, auto falls back to extension://bridge
        assert_eq!(
            resolve_auto_candidates(&only_stale, true).unwrap(),
            EXTENSION_BRIDGE_URL
        );

        // With a live port, auto prefers native Chrome over extension bridge
        let live_listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let live_port = live_listener.local_addr().unwrap().port();
        let live = dir.join("live");
        std::fs::write(&live, format!("{live_port}\n/devtools/browser/live\n")).unwrap();

        let mixed = vec![
            ChromeChannelCandidate {
                channel: "default".into(),
                name: "Google Chrome".into(),
                path: stale,
            },
            ChromeChannelCandidate {
                channel: "chrome-canary".into(),
                name: "Google Chrome Canary".into(),
                path: live,
            },
        ];
        assert_eq!(
            resolve_auto_candidates(&mixed, true).unwrap(),
            format!("ws://127.0.0.1:{live_port}/devtools/browser/live")
        );

        drop(live_listener);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

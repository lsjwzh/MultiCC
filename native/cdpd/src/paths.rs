//! 落盘位置与 Chrome DevToolsActivePort 多渠道发现。
//!
//! 调用方统一通过本模块（或 `multicc-cdpd paths` / `multicc-cdpd discover`）解析地址，
//! 确保守护进程、服务端与命令行脚本始终指向同一个 socket / 命名管道路径与 Chrome 通道。
//!
//! 刻意**不**跟随 XDG_RUNTIME_DIR 之类按登录方式变化的变量：服务端由 launchd /
//! systemd 拉起、脚本从终端或 cron 跑，它们的环境不一样，地址却必须一样。

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};

/// Chrome 多渠道别名及展示名（按 `auto` 自动发现优先级排列）。
pub const CHROME_CHANNELS: [(&str, &str); 5] = [
    ("default", "Google Chrome"),
    ("chrome-beta", "Google Chrome Beta"),
    ("chrome-canary", "Google Chrome Canary"),
    ("chromium", "Chromium"),
    ("edge", "Microsoft Edge"),
];

/// Extension bridge 对应的规范上游 URL。
pub const EXTENSION_BRIDGE_URL: &str = "extension://bridge";

/// 判定已有但端口不通的 DevToolsActivePort 为陈旧的回环探活超时。
pub const LOOPBACK_PROBE_TIMEOUT: Duration = Duration::from_millis(120);

#[derive(Debug, Clone)]
pub struct Paths {
    pub dir: PathBuf,
    /// unix socket 路径；Windows 上是命名管道名。
    pub socket: PathBuf,
    pub lock: PathBuf,
    pub log: PathBuf,
    pub endpoint: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivePortEndpoint {
    pub host: String,
    pub port: u16,
    pub path: String,
    pub ws_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChromeChannelCandidate {
    pub channel: String,
    pub name: String,
    pub path: PathBuf,
}

#[derive(Debug, Clone)]
pub struct DiscoveredChannel {
    pub channel: String,
    pub name: String,
    pub path: PathBuf,
    pub exists: bool,
    pub valid: bool,
    pub ws_url: Option<String>,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub age_secs: Option<u64>,
    pub stale: bool,
    pub reachable: bool,
    pub error: Option<String>,
}

impl DiscoveredChannel {
    pub fn to_json(&self) -> Value {
        json!({
            "channel": self.channel,
            "name": self.name,
            "path": self.path.to_string_lossy(),
            "exists": self.exists,
            "valid": self.valid,
            "wsUrl": self.ws_url,
            "host": self.host,
            "port": self.port,
            "ageSecs": self.age_secs,
            "stale": self.stale,
            "reachable": self.reachable,
            "error": self.error,
        })
    }
}

fn var(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
}

pub fn resolve() -> Paths {
    let dir = var("MULTICC_CDP_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(default_dir);
    let socket = var("MULTICC_CDP_SOCK")
        .map(PathBuf::from)
        .unwrap_or_else(|| default_socket(&dir));
    Paths {
        lock: dir.join("cdpd.lock"),
        log: dir.join("cdpd.log"),
        endpoint: dir.join("endpoint.json"),
        socket,
        dir,
    }
}

#[cfg(unix)]
fn default_dir() -> PathBuf {
    PathBuf::from(var("HOME").unwrap_or_else(|| "/tmp".into()))
        .join(".multicc")
        .join("cdpd")
}

#[cfg(windows)]
fn default_dir() -> PathBuf {
    PathBuf::from(var("USERPROFILE").unwrap_or_else(|| "C:\\".into()))
        .join(".multicc")
        .join("cdpd")
}

#[cfg(unix)]
fn default_socket(dir: &Path) -> PathBuf {
    dir.join("cdp.sock")
}

/// 命名管道是全机共享的命名空间：不带用户名，多用户机器上第二个用户的网关
/// 根本起不来（first_pipe_instance），更糟的是会连到别人的网关上。
#[cfg(windows)]
fn default_socket(_dir: &Path) -> PathBuf {
    PathBuf::from(format!(r"\\.\pipe\multicc-cdpd-{}", pipe_user()))
}

#[cfg(windows)]
fn pipe_user() -> String {
    sanitize_user(&var("USERNAME").unwrap_or_else(|| "default".into()))
}

pub fn sanitize_user(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "default".into()
    } else {
        cleaned
    }
}

/// sun_path 的上限（含结尾 NUL）：macOS 104，Linux 108。超长时 bind 只会报一个
/// 看不出原因的 EINVAL，所以提前给出可操作的错误。
#[cfg(unix)]
pub fn check_socket_len(path: &Path) -> Result<(), String> {
    let limit = if cfg!(target_os = "macos") { 103 } else { 107 };
    let len = path.as_os_str().len();
    if len > limit {
        return Err(format!(
            "socket path is {len} bytes, the OS limit is {limit}: {} (set MULTICC_CDP_SOCK to a shorter path)",
            path.display()
        ));
    }
    Ok(())
}

impl Paths {
    pub fn to_json(&self) -> Value {
        json!({
            "dir": self.dir.to_string_lossy(),
            "socket": self.socket.to_string_lossy(),
            "lock": self.lock.to_string_lossy(),
            "log": self.log.to_string_lossy(),
            "endpoint": self.endpoint.to_string_lossy(),
        })
    }
}

pub fn current_os() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(windows) {
        "windows"
    } else {
        "linux"
    }
}

fn current_profile_base() -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(std::env::var("LOCALAPPDATA").unwrap_or_default())
    } else {
        PathBuf::from(std::env::var("HOME").unwrap_or_default())
    }
}

/// 标准化渠道别名（如 `chrome` / `chrome-stable` -> `default`）。
pub fn canonical_channel_alias(alias: &str) -> Option<&'static str> {
    match alias.trim().to_ascii_lowercase().as_str() {
        "default" | "chrome" | "chrome-stable" => Some("default"),
        "chrome-beta" | "beta" => Some("chrome-beta"),
        "chrome-canary" | "canary" | "chrome-unstable" | "chrome-sxs" => Some("chrome-canary"),
        "chromium" => Some("chromium"),
        "edge" | "msedge" | "microsoft-edge" => Some("edge"),
        _ => None,
    }
}

pub fn is_extension_alias(spec: &str) -> bool {
    matches!(
        spec.trim().to_ascii_lowercase().as_str(),
        "extension" | "bridge" | "ext"
    )
}

pub fn is_auto_alias(spec: &str) -> bool {
    spec.trim().eq_ignore_ascii_case("auto")
}

/// 按指定 OS 与根目录生成各浏览器渠道的 DevToolsActivePort 候选路径（便于跨平台单测）。
pub fn chrome_channel_candidates_for(os: &str, base: &Path) -> Vec<ChromeChannelCandidate> {
    let rels: [(&str, &str, &str); 5] = match os {
        "macos" => [
            (
                "default",
                "Google Chrome",
                "Library/Application Support/Google/Chrome/DevToolsActivePort",
            ),
            (
                "chrome-beta",
                "Google Chrome Beta",
                "Library/Application Support/Google/Chrome Beta/DevToolsActivePort",
            ),
            (
                "chrome-canary",
                "Google Chrome Canary",
                "Library/Application Support/Google/Chrome Canary/DevToolsActivePort",
            ),
            (
                "chromium",
                "Chromium",
                "Library/Application Support/Chromium/DevToolsActivePort",
            ),
            (
                "edge",
                "Microsoft Edge",
                "Library/Application Support/Microsoft Edge/DevToolsActivePort",
            ),
        ],
        "windows" => [
            (
                "default",
                "Google Chrome",
                "Google\\Chrome\\User Data\\DevToolsActivePort",
            ),
            (
                "chrome-beta",
                "Google Chrome Beta",
                "Google\\Chrome Beta\\User Data\\DevToolsActivePort",
            ),
            (
                "chrome-canary",
                "Google Chrome Canary",
                "Google\\Chrome SxS\\User Data\\DevToolsActivePort",
            ),
            (
                "chromium",
                "Chromium",
                "Chromium\\User Data\\DevToolsActivePort",
            ),
            (
                "edge",
                "Microsoft Edge",
                "Microsoft\\Edge\\User Data\\DevToolsActivePort",
            ),
        ],
        _ => [
            (
                "default",
                "Google Chrome",
                ".config/google-chrome/DevToolsActivePort",
            ),
            (
                "chrome-beta",
                "Google Chrome Beta",
                ".config/google-chrome-beta/DevToolsActivePort",
            ),
            (
                "chrome-canary",
                "Google Chrome Canary",
                ".config/google-chrome-unstable/DevToolsActivePort",
            ),
            (
                "chromium",
                "Chromium",
                ".config/chromium/DevToolsActivePort",
            ),
            (
                "edge",
                "Microsoft Edge",
                ".config/microsoft-edge/DevToolsActivePort",
            ),
        ],
    };

    rels.into_iter()
        .map(|(channel, name, rel)| ChromeChannelCandidate {
            channel: channel.to_string(),
            name: name.to_string(),
            path: base.join(rel),
        })
        .collect()
}

pub fn chrome_channel_candidates() -> Vec<ChromeChannelCandidate> {
    chrome_channel_candidates_for(current_os(), &current_profile_base())
}

pub fn chrome_channel_path_for(os: &str, base: &Path, alias: &str) -> Option<PathBuf> {
    let canonical = canonical_channel_alias(alias)?;
    chrome_channel_candidates_for(os, base)
        .into_iter()
        .find(|c| c.channel == canonical)
        .map(|c| c.path)
}

pub fn chrome_channel_path(alias: &str) -> Option<PathBuf> {
    chrome_channel_path_for(current_os(), &current_profile_base(), alias)
}

/// 用户日常 Chrome（默认 profile）的 DevToolsActivePort。
pub fn default_active_port_file() -> PathBuf {
    chrome_channel_path("default")
        .unwrap_or_else(|| current_profile_base().join("DevToolsActivePort"))
}

/// 解析 DevToolsActivePort，兼容：
/// 1. 标准两行：`PORT\n/devtools/browser/<id>`
/// 2. 带 host：`HOST:PORT\n/devtools/browser/<id>`（含 `[::1]:PORT` / `localhost:PORT`）
/// 3. 完整 ws URL：`ws://HOST:PORT/devtools/browser/<id>`（首行或次行）
pub fn parse_active_port_endpoint(raw: &str) -> Option<ActivePortEndpoint> {
    let mut lines = raw.lines().map(str::trim);
    let first = lines.next()?;
    if first.is_empty() {
        return None;
    }

    if let Some(ep) = parse_ws_url_endpoint(first) {
        return Some(ep);
    }

    let (host, port) = parse_host_and_port(first)?;
    let second = lines.next()?;
    if let Some(ep) = parse_ws_url_endpoint(second) {
        return Some(ep);
    }
    if !second.starts_with("/devtools/browser/") || second.len() <= "/devtools/browser/".len() {
        return None;
    }
    let path = second.to_string();
    let ws_url = format!("ws://{host}:{port}{path}");
    Some(ActivePortEndpoint {
        host,
        port,
        path,
        ws_url,
    })
}

pub fn parse_active_port(raw: &str) -> Option<(u16, String)> {
    parse_active_port_endpoint(raw).map(|ep| (ep.port, ep.path))
}

fn parse_host_and_port(line: &str) -> Option<(String, u16)> {
    if let Ok(port) = line.parse::<u16>() {
        return (port > 0).then(|| ("127.0.0.1".to_string(), port));
    }
    if let Some(rest) = line.strip_prefix('[') {
        let (addr, after) = rest.split_once("]:")?;
        let port = after.parse::<u16>().ok().filter(|p| *p > 0)?;
        if addr.is_empty() || addr.contains(char::is_whitespace) {
            return None;
        }
        return Some((format!("[{addr}]"), port));
    }
    let (host, port_str) = line.rsplit_once(':')?;
    if host.is_empty() || host.contains(char::is_whitespace) || host.contains('/') {
        return None;
    }
    let port = port_str.parse::<u16>().ok().filter(|p| *p > 0)?;
    Some((host.to_string(), port))
}

fn parse_ws_url_endpoint(line: &str) -> Option<ActivePortEndpoint> {
    let (scheme, rest) = if let Some(r) = line.strip_prefix("ws://") {
        ("ws", r)
    } else {
        ("wss", line.strip_prefix("wss://")?)
    };
    let slash = rest.find('/')?;
    let authority = &rest[..slash];
    let path = &rest[slash..];
    if !path.starts_with("/devtools/browser/") || path.len() <= "/devtools/browser/".len() {
        return None;
    }
    if authority.contains('@') {
        return None;
    }
    let (host, port) = parse_host_and_port(authority)?;
    Some(ActivePortEndpoint {
        ws_url: format!("{scheme}://{host}:{port}{path}"),
        host,
        port,
        path: path.to_string(),
    })
}

pub fn active_port_age_secs(path: &Path) -> Option<u64> {
    std::fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .elapsed()
        .ok()
        .map(|d| d.as_secs())
}

fn loopback_socket_addr(host: &str, port: u16) -> Option<SocketAddr> {
    let lower = host.to_ascii_lowercase();
    if lower == "localhost" || lower == "127.0.0.1" {
        return Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port));
    }
    if lower == "[::1]" || lower == "::1" {
        return Some(SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), port));
    }
    let trimmed = lower.trim_start_matches('[').trim_end_matches(']');
    trimmed
        .parse::<IpAddr>()
        .ok()
        .filter(|ip| ip.is_loopback())
        .map(|ip| SocketAddr::new(ip, port))
}

/// 同步快速探测本机回环端口是否在监听（用于 `auto` 自动发现选活实例）。
pub fn is_loopback_port_open(host: &str, port: u16, timeout: Duration) -> bool {
    let Some(addr) = loopback_socket_addr(host, port) else {
        return false;
    };
    TcpStream::connect_timeout(&addr, timeout).is_ok()
}

/// 异步快速探测本机回环端口是否在监听（用于 `discover`）。
pub async fn probe_loopback_port_async(host: &str, port: u16, timeout: Duration) -> bool {
    let Some(addr) = loopback_socket_addr(host, port) else {
        return false;
    };
    tokio::time::timeout(timeout, tokio::net::TcpStream::connect(addr))
        .await
        .is_ok_and(|res| res.is_ok())
}

/// 批量探测一组 Chrome 渠道候选的 DevToolsActivePort 状态（存在、合法性、年龄、可达性）。
pub async fn discover_channels(candidates: &[ChromeChannelCandidate]) -> Vec<DiscoveredChannel> {
    let mut results = Vec::with_capacity(candidates.len());
    for candidate in candidates {
        let exists = candidate.path.exists();
        if !exists {
            results.push(DiscoveredChannel {
                channel: candidate.channel.clone(),
                name: candidate.name.clone(),
                path: candidate.path.clone(),
                exists: false,
                valid: false,
                ws_url: None,
                host: None,
                port: None,
                age_secs: None,
                stale: false,
                reachable: false,
                error: None,
            });
            continue;
        }
        let age_secs = active_port_age_secs(&candidate.path);
        match std::fs::read_to_string(&candidate.path) {
            Ok(raw) => match parse_active_port_endpoint(&raw) {
                Some(ep) => {
                    let reachable =
                        probe_loopback_port_async(&ep.host, ep.port, LOOPBACK_PROBE_TIMEOUT).await;
                    results.push(DiscoveredChannel {
                        channel: candidate.channel.clone(),
                        name: candidate.name.clone(),
                        path: candidate.path.clone(),
                        exists: true,
                        valid: true,
                        ws_url: Some(ep.ws_url),
                        host: Some(ep.host),
                        port: Some(ep.port),
                        age_secs,
                        stale: !reachable,
                        reachable,
                        error: if reachable {
                            None
                        } else {
                            Some("DevToolsActivePort exists but port is not listening (stale file or Chrome closed)".into())
                        },
                    });
                }
                None => {
                    results.push(DiscoveredChannel {
                        channel: candidate.channel.clone(),
                        name: candidate.name.clone(),
                        path: candidate.path.clone(),
                        exists: true,
                        valid: false,
                        ws_url: None,
                        host: None,
                        port: None,
                        age_secs,
                        stale: true,
                        reachable: false,
                        error: Some("file is not a valid DevToolsActivePort".into()),
                    });
                }
            },
            Err(error) => {
                results.push(DiscoveredChannel {
                    channel: candidate.channel.clone(),
                    name: candidate.name.clone(),
                    path: candidate.path.clone(),
                    exists: true,
                    valid: false,
                    ws_url: None,
                    host: None,
                    port: None,
                    age_secs,
                    stale: false,
                    reachable: false,
                    error: Some(format!("cannot read file: {error}")),
                });
            }
        }
    }
    results
}

/// 当默认/指定渠道 DevToolsActivePort 缺失时给出清晰、可执行的诊断提示。
pub fn missing_active_port_diagnostic(
    spec: &str,
    path: &Path,
    io_error: &std::io::Error,
) -> String {
    let channel_hint = if canonical_channel_alias(spec).is_some() || is_auto_alias(spec) {
        "Note: Chrome 136+ blocks --remote-debugging-port on the default user data directory. \
         Enable native remote debugging in Chrome 144/146+ at chrome://inspect/#remote-debugging \
         (writes DevToolsActivePort for auto-connect), OR load the lightweight MV3 extension at \
         extensions/multicc-cdp-bridge in chrome://extensions and connect with --active-port extension (or auto)."
    } else {
        "Is remote debugging enabled in that Chrome? For Chrome 144/146+, enable \
         chrome://inspect/#remote-debugging, or use extensions/multicc-cdp-bridge with --active-port extension."
    };
    format!("cannot read {}: {io_error}. {channel_hint}", path.display())
}

/// 当目标地址连接被拒 / DevToolsActivePort 过期时的可执行诊断提示。
pub fn unreachable_active_port_diagnostic(url: &str, reason: &str) -> String {
    format!(
        "cannot connect to {url}: {reason}. The DevToolsActivePort file may be stale or Chrome \
         remote debugging is off (Chrome 136+ ignores --remote-debugging-port on the default profile). \
         Enable chrome://inspect/#remote-debugging in Chrome 144/146+, or load extensions/multicc-cdp-bridge \
         and use --active-port extension."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_names_are_safe_in_a_pipe_name() {
        assert_eq!(sanitize_user("Zhang San"), "Zhang_San");
        assert_eq!(sanitize_user("a\\b"), "a_b");
        assert_eq!(sanitize_user(""), "default");
    }

    #[cfg(unix)]
    #[test]
    fn overlong_socket_paths_are_refused_with_a_hint() {
        let long = PathBuf::from(format!("/tmp/{}/cdp.sock", "x".repeat(120)));
        assert!(check_socket_len(&long)
            .unwrap_err()
            .contains("MULTICC_CDP_SOCK"));
        assert!(check_socket_len(Path::new("/tmp/cdp.sock")).is_ok());
    }

    #[test]
    fn multi_channel_discovery_paths_cover_macos_linux_and_windows() {
        let mac = chrome_channel_candidates_for("macos", Path::new("/Users/alice"));
        assert_eq!(mac.len(), 5);
        assert_eq!(
            mac[0].path,
            PathBuf::from(
                "/Users/alice/Library/Application Support/Google/Chrome/DevToolsActivePort"
            )
        );
        assert_eq!(
            chrome_channel_path_for("macos", Path::new("/Users/alice"), "chrome-beta").unwrap(),
            PathBuf::from(
                "/Users/alice/Library/Application Support/Google/Chrome Beta/DevToolsActivePort"
            )
        );
        assert_eq!(
            chrome_channel_path_for("macos", Path::new("/Users/alice"), "chrome-canary").unwrap(),
            PathBuf::from(
                "/Users/alice/Library/Application Support/Google/Chrome Canary/DevToolsActivePort"
            )
        );
        assert_eq!(
            chrome_channel_path_for("macos", Path::new("/Users/alice"), "chromium").unwrap(),
            PathBuf::from("/Users/alice/Library/Application Support/Chromium/DevToolsActivePort")
        );
        assert_eq!(
            chrome_channel_path_for("macos", Path::new("/Users/alice"), "edge").unwrap(),
            PathBuf::from(
                "/Users/alice/Library/Application Support/Microsoft Edge/DevToolsActivePort"
            )
        );

        let linux = chrome_channel_candidates_for("linux", Path::new("/home/alice"));
        assert_eq!(
            linux[0].path,
            PathBuf::from("/home/alice/.config/google-chrome/DevToolsActivePort")
        );
        assert_eq!(
            chrome_channel_path_for("linux", Path::new("/home/alice"), "chromium").unwrap(),
            PathBuf::from("/home/alice/.config/chromium/DevToolsActivePort")
        );

        let win =
            chrome_channel_candidates_for("windows", Path::new("C:\\Users\\alice\\AppData\\Local"));
        assert!(win[0]
            .path
            .to_string_lossy()
            .contains("Google\\Chrome\\User Data\\DevToolsActivePort"));
        assert!(chrome_channel_path_for(
            "windows",
            Path::new("C:\\Users\\alice\\AppData\\Local"),
            "chrome-canary"
        )
        .unwrap()
        .to_string_lossy()
        .contains("Chrome SxS\\User Data\\DevToolsActivePort"));
    }

    #[test]
    fn parse_active_port_endpoint_supports_standard_host_and_ws_formats() {
        let std_ep = parse_active_port_endpoint("58142\n/devtools/browser/abc-123\n").unwrap();
        assert_eq!(std_ep.host, "127.0.0.1");
        assert_eq!(std_ep.port, 58142);
        assert_eq!(std_ep.path, "/devtools/browser/abc-123");
        assert_eq!(
            std_ep.ws_url,
            "ws://127.0.0.1:58142/devtools/browser/abc-123"
        );

        let host_ep =
            parse_active_port_endpoint("localhost:9222\r\n/devtools/browser/def\r\n").unwrap();
        assert_eq!(host_ep.host, "localhost");
        assert_eq!(host_ep.port, 9222);
        assert_eq!(host_ep.ws_url, "ws://localhost:9222/devtools/browser/def");

        let ipv6_ep = parse_active_port_endpoint("[::1]:9333\n/devtools/browser/v6").unwrap();
        assert_eq!(ipv6_ep.host, "[::1]");
        assert_eq!(ipv6_ep.port, 9333);
        assert_eq!(ipv6_ep.ws_url, "ws://[::1]:9333/devtools/browser/v6");

        let ws_ep =
            parse_active_port_endpoint("ws://127.0.0.1:9444/devtools/browser/full-url").unwrap();
        assert_eq!(ws_ep.port, 9444);
        assert_eq!(ws_ep.path, "/devtools/browser/full-url");
        assert_eq!(
            ws_ep.ws_url,
            "ws://127.0.0.1:9444/devtools/browser/full-url"
        );

        // Invalid formats must still be rejected.
        assert!(parse_active_port_endpoint("0\n/devtools/browser/abc").is_none());
        assert!(parse_active_port_endpoint("58142\n/json").is_none());
        assert!(parse_active_port_endpoint("58142\n/devtools/browser/").is_none());
        assert!(parse_active_port_endpoint("").is_none());
    }

    #[test]
    fn missing_default_diagnostic_mentions_chrome_146_and_extension_bridge() {
        let err = std::io::Error::new(std::io::ErrorKind::NotFound, "No such file or directory");
        let msg =
            missing_active_port_diagnostic("default", Path::new("/tmp/DevToolsActivePort"), &err);
        assert!(msg.contains("Chrome 136+"));
        assert!(msg.contains("chrome://inspect/#remote-debugging"));
        assert!(msg.contains("extensions/multicc-cdp-bridge"));
    }

    #[tokio::test]
    async fn discover_channels_detects_live_and_stale_active_port_files() {
        let dir =
            std::env::temp_dir().join(format!("multicc-cdpd-discover-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let live_port = listener.local_addr().unwrap().port();
        let live_file = dir.join("live-DevToolsActivePort");
        std::fs::write(
            &live_file,
            format!("{live_port}\n/devtools/browser/live-id\n"),
        )
        .unwrap();

        // Bind then drop to obtain an unused closed port.
        let closed_listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let dead_port = closed_listener.local_addr().unwrap().port();
        drop(closed_listener);
        let stale_file = dir.join("stale-DevToolsActivePort");
        std::fs::write(
            &stale_file,
            format!("{dead_port}\n/devtools/browser/dead-id\n"),
        )
        .unwrap();

        let missing_file = dir.join("missing-DevToolsActivePort");

        let candidates = vec![
            ChromeChannelCandidate {
                channel: "default".into(),
                name: "Google Chrome".into(),
                path: live_file,
            },
            ChromeChannelCandidate {
                channel: "chrome-beta".into(),
                name: "Google Chrome Beta".into(),
                path: stale_file,
            },
            ChromeChannelCandidate {
                channel: "chromium".into(),
                name: "Chromium".into(),
                path: missing_file,
            },
        ];

        let discovered = discover_channels(&candidates).await;
        assert_eq!(discovered.len(), 3);

        assert!(discovered[0].exists);
        assert!(discovered[0].valid);
        assert!(discovered[0].reachable);
        assert!(!discovered[0].stale);
        assert_eq!(discovered[0].port, Some(live_port));

        assert!(discovered[1].exists);
        assert!(discovered[1].valid);
        assert!(!discovered[1].reachable);
        assert!(discovered[1].stale);
        assert_eq!(discovered[1].port, Some(dead_port));

        assert!(!discovered[2].exists);
        assert!(!discovered[2].valid);
        assert!(!discovered[2].reachable);

        let _ = std::fs::remove_dir_all(&dir);
    }
}

//! Boot-time provisioner for the local `multicc-cdpd` CDP gateway daemon.
//!
//! Chrome 144+ prompts the user to allow remote debugging per WebSocket
//! connection. `multicc-cdpd` stays resident across gateway restarts and
//! multiplexes local callers onto a single approved upstream connection per
//! Chrome instance.
//!
//! Calling [`ensure_on_start`] is fire-and-forget safe: it never panics,
//! never blocks gateway boot for long, and spawns `multicc-cdpd` detached so
//! gateway restarts never kill it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// Local IPC protocol version expected from `multicc-cdpd`
/// (must match `native/cdpd/src/lib.rs::PROTOCOL_VERSION`).
///
/// 3 is the first version whose daemon never calls `osascript`/System Events itself:
/// protocol-2 daemons predate the MultiCC Agent delegation and make macOS attribute the
/// accessibility request to `multicc-gateway`, so they must be retired at gateway boot.
pub const PROTOCOL_VERSION: u32 = 3;

const PING_TIMEOUT: Duration = Duration::from_millis(1500);
const START_WAIT: Duration = Duration::from_secs(2);
const POLL_INTERVAL: Duration = Duration::from_millis(100);
const RETIRE_WAIT: Duration = Duration::from_millis(1500);

#[cfg(windows)]
const BIN_NAME: &str = "multicc-cdpd.exe";
#[cfg(not(windows))]
const BIN_NAME: &str = "multicc-cdpd";

const DAEMON_ENV_KEEP: &[&str] = &[
    "HOME",
    "USERPROFILE",
    "LOCALAPPDATA",
    "APPDATA",
    "USERNAME",
    "PATH",
    "TMPDIR",
    "TEMP",
    "TMP",
    "LANG",
    "MULTICC_AGENT_SOCK",
    "MULTICC_AGENT_DIR",
    "SystemRoot",
    "SYSTEMROOT",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CdpdPaths {
    pub(crate) dir: PathBuf,
    pub(crate) socket: PathBuf,
    pub(crate) log: PathBuf,
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

pub(crate) fn is_disabled_env(gateway: Option<&str>, autostart: Option<&str>) -> bool {
    gateway.map(str::trim) == Some("0") || autostart.map(str::trim) == Some("0")
}

pub(crate) fn is_autostart_disabled() -> bool {
    is_disabled_env(
        std::env::var("MULTICC_CDP_GATEWAY").ok().as_deref(),
        std::env::var("MULTICC_CDP_AUTOSTART").ok().as_deref(),
    )
}

pub(crate) fn sanitize_user(name: &str) -> String {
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
        "default".to_owned()
    } else {
        cleaned
    }
}

pub(crate) fn platform_arch_dir() -> String {
    let os = if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(target_os = "windows") {
        "win32"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        std::env::consts::OS
    };
    let arch = if cfg!(target_arch = "x86_64") {
        "x64"
    } else if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        std::env::consts::ARCH
    };
    format!("{os}-{arch}")
}

/// Resolve `multicc-cdpd` paths matching `native/cdpd/src/paths.rs`.
pub(crate) fn resolve_paths_from(
    home_dir: &Path,
    cdp_dir_env: Option<&str>,
    cdp_sock_env: Option<&str>,
    username_env: Option<&str>,
) -> CdpdPaths {
    let dir = cdp_dir_env
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let base = if home_dir.as_os_str().is_empty() {
                if cfg!(windows) {
                    PathBuf::from(r"C:\")
                } else {
                    PathBuf::from("/tmp")
                }
            } else {
                home_dir.to_path_buf()
            };
            base.join(".multicc").join("cdpd")
        });

    let socket = cdp_sock_env
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            if cfg!(windows) {
                let user = sanitize_user(username_env.unwrap_or("default"));
                PathBuf::from(format!(r"\\.\pipe\multicc-cdpd-{user}"))
            } else {
                dir.join("cdp.sock")
            }
        });

    CdpdPaths {
        log: dir.join("cdpd.log"),
        socket,
        dir,
    }
}

pub(crate) fn resolve_paths(home_dir: &Path) -> CdpdPaths {
    resolve_paths_from(
        home_dir,
        non_empty_env("MULTICC_CDP_DIR").as_deref(),
        non_empty_env("MULTICC_CDP_SOCK").as_deref(),
        non_empty_env("USERNAME").as_deref(),
    )
}

/// Ordered candidate locations for the `multicc-cdpd` binary.
pub(crate) fn resolve_binary_candidates(
    package_root: &Path,
    current_exe: Option<&Path>,
    cdpd_bin_env: Option<&str>,
    legacy_cdp_bin_env: Option<&str>,
) -> Vec<PathBuf> {
    let mut candidates = Vec::with_capacity(5);
    if let Some(bin) = cdpd_bin_env.map(str::trim).filter(|s| !s.is_empty()) {
        candidates.push(PathBuf::from(bin));
    }
    if let Some(bin) = legacy_cdp_bin_env.map(str::trim).filter(|s| !s.is_empty()) {
        let path = PathBuf::from(bin);
        if !candidates.contains(&path) {
            candidates.push(path);
        }
    }
    if let Some(parent) = current_exe.and_then(Path::parent) {
        let sibling = parent.join(BIN_NAME);
        if !candidates.contains(&sibling) {
            candidates.push(sibling);
        }
    }
    let release = package_root
        .join("native")
        .join("target")
        .join("release")
        .join(BIN_NAME);
    if !candidates.contains(&release) {
        candidates.push(release);
    }
    let prebuilt = package_root
        .join("native")
        .join("prebuilt")
        .join(platform_arch_dir())
        .join(BIN_NAME);
    if !candidates.contains(&prebuilt) {
        candidates.push(prebuilt);
    }
    candidates
}

pub(crate) fn resolve_binary(
    package_root: &Path,
    current_exe: Option<&Path>,
    cdpd_bin_env: Option<&str>,
    legacy_cdp_bin_env: Option<&str>,
) -> Option<PathBuf> {
    resolve_binary_candidates(package_root, current_exe, cdpd_bin_env, legacy_cdp_bin_env)
        .into_iter()
        .find(|path| std::fs::metadata(path).is_ok_and(|meta| meta.is_file()))
}

/// Parse the protocol version from a `multicc-cdpd` ping response.
///
/// Protocol v2+ returns `{"ok": true, "protocol": 3, "version": "0.4.1", ...}`.
/// Legacy protocol v1 returned `{"ok": true, "version": 1}`.
pub(crate) fn protocol_version_of(pong: &Value) -> Option<u32> {
    if pong.get("ok").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let version = pong
        .get("protocol")
        .and_then(Value::as_u64)
        .or_else(|| pong.get("version").and_then(Value::as_u64))?;
    u32::try_from(version).ok()
}

pub(crate) fn is_healthy_pong(pong: &Value) -> bool {
    protocol_version_of(pong).is_some_and(|version| version >= PROTOCOL_VERSION)
}

/// 从 ping 响应里取 daemon 自报的可执行文件指纹(协议 3 提供该字段的构建起)。
/// 缺省表示 daemon 二进制早于该特性,视为过期。
pub(crate) fn pong_binary_fingerprint(pong: &Value) -> Option<Value> {
    pong.get("binary")
        .filter(|value| value.is_object())
        .cloned()
}

/// 计算磁盘上某个 cdpd 二进制文件的指纹,格式与 daemon 自报值一致。
fn file_fingerprint(path: &Path) -> Option<Value> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())?
        .as_secs();
    Some(json!({ "mtime": mtime, "len": meta.len() }))
}

/// 常驻 daemon 跑的是不是网关将要启动的那个二进制。
///
/// 协议号没变不代表行为没变:本机从源码工作树直接跑,合并落地后
/// `target/release` 里的二进制可能还是旧构建,而旧进程协议号相同,ping 永远
/// 判健康。daemon 自报其 `current_exe` 的 (mtime, len),与候选二进制不一致
/// 即视为过期,网关启动时替换一次。
///
/// 两个安装共享同一 `~/.multicc/cdpd` socket 时,交替启动会在每次启动时各
/// 换一次 daemon(有日志,仅启动瞬间);这是「运行中的二进制必须等于随包
/// 二进制」的代价。
fn resident_matches_shipped_binary(pong: &Value, binary: Option<&Path>) -> bool {
    let Some(binary) = binary else {
        return true; // 没有候选二进制可比对/替换,保持现状
    };
    let Some(resident) = pong_binary_fingerprint(pong) else {
        return false; // daemon 早于指纹特性,必然旧于随包二进制
    };
    match file_fingerprint(binary) {
        Some(disk) => disk == resident,
        None => true, // 随包二进制不可读,不为无法核验的事折腾
    }
}

/// Filter environment variables passed to the detached `multicc-cdpd` daemon
/// so gateway secrets / API keys are never inherited by the resident process.
pub(crate) fn filter_daemon_env<I, K, V>(vars: I) -> BTreeMap<String, String>
where
    I: IntoIterator<Item = (K, V)>,
    K: Into<String>,
    V: Into<String>,
{
    let mut out = BTreeMap::new();
    for (key, value) in vars {
        let mut key = key.into();
        if cfg!(windows) {
            key.make_ascii_uppercase();
        }
        if DAEMON_ENV_KEEP.contains(&key.as_str())
            || key.starts_with("MULTICC_CDP_")
            || (cfg!(windows) && matches!(key.as_str(), "COMSPEC" | "WINDIR" | "PATHEXT"))
        {
            out.insert(key, value.into());
        }
    }
    out
}

#[cfg(unix)]
async fn request_ipc(socket: &Path, body: &Value, timeout: Duration) -> Option<Value> {
    let payload = format!("{body}\n");
    tokio::time::timeout(timeout, async move {
        let mut stream = tokio::net::UnixStream::connect(socket).await.ok()?;
        stream.write_all(payload.as_bytes()).await.ok()?;
        stream.flush().await.ok()?;
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        let bytes = reader.read_line(&mut line).await.ok()?;
        if bytes == 0 {
            return None;
        }
        serde_json::from_str::<Value>(line.trim()).ok()
    })
    .await
    .ok()
    .flatten()
}

#[cfg(windows)]
async fn request_ipc(socket: &Path, body: &Value, timeout: Duration) -> Option<Value> {
    use tokio::net::windows::named_pipe::ClientOptions;

    let name = socket.to_string_lossy().into_owned();
    let payload = format!("{body}\n");
    tokio::time::timeout(timeout, async move {
        let mut client = loop {
            match ClientOptions::new().open(&name) {
                Ok(client) => break client,
                Err(error) if error.raw_os_error() == Some(231) => {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                Err(_) => return None,
            }
        };
        client.write_all(payload.as_bytes()).await.ok()?;
        client.flush().await.ok()?;
        let mut reader = BufReader::new(client);
        let mut line = String::new();
        let bytes = reader.read_line(&mut line).await.ok()?;
        if bytes == 0 {
            return None;
        }
        serde_json::from_str::<Value>(line.trim()).ok()
    })
    .await
    .ok()
    .flatten()
}

async fn ping(socket: &Path) -> Option<Value> {
    request_ipc(socket, &json!({ "op": "ping" }), PING_TIMEOUT).await
}

async fn retire_outdated(socket: &Path) -> bool {
    let reply = request_ipc(
        socket,
        &json!({ "op": "shutdown", "force": true }),
        PING_TIMEOUT,
    )
    .await;
    if reply.as_ref().and_then(|v| v["ok"].as_bool()) != Some(true) {
        return false;
    }
    let deadline = Instant::now() + RETIRE_WAIT;
    while Instant::now() < deadline {
        if ping(socket).await.is_none() {
            return true;
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
    false
}

fn ensure_private_dir(dir: &Path) {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    let _ = builder.create(dir);
}

fn spawn_detached(binary: &Path, paths: &CdpdPaths) -> Result<(), String> {
    ensure_private_dir(&paths.dir);
    let mut cmd = tokio::process::Command::new(binary);
    cmd.arg("serve")
        .current_dir(&paths.dir)
        .env_clear()
        .envs(filter_daemon_env(std::env::vars()))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(false);

    #[cfg(unix)]
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                let _ = libc::setpgid(0, 0);
            }
            Ok(())
        });
    }

    #[cfg(windows)]
    {
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS | CREATE_NO_WINDOW);
    }

    let mut child = cmd
        .spawn()
        .map_err(|error| format!("spawn {}: {error}", binary.display()))?;
    // Reap asynchronously if the daemon later exits on idle while gateway is still alive;
    // because it is detached with `kill_on_drop(false)`, gateway restarts leave it running.
    tokio::spawn(async move {
        let _ = child.wait().await;
    });
    Ok(())
}

/// Ensure `multicc-cdpd` is running, speaks at least [`PROTOCOL_VERSION`],
/// and runs the same binary the gateway would launch
/// (see [`resident_matches_shipped_binary`]).
///
/// Designed for fire-and-forget invocation at gateway boot (`tokio::spawn`).
/// Logs concise status lines and never panics or aborts startup.
pub async fn ensure_on_start(package_root: PathBuf, home_dir: PathBuf) {
    if is_autostart_disabled() {
        return;
    }
    let paths = resolve_paths(&home_dir);
    if let Some(pong) = ping(&paths.socket).await {
        let current_exe = std::env::current_exe().ok();
        let binary = resolve_binary(
            &package_root,
            current_exe.as_deref(),
            non_empty_env("MULTICC_CDPD_BIN").as_deref(),
            non_empty_env("MULTICC_CDP_BIN").as_deref(),
        );
        let outdated_reason = if !is_healthy_pong(&pong) {
            Some(format!(
                "protocol {} (< {PROTOCOL_VERSION})",
                protocol_version_of(&pong).unwrap_or(0)
            ))
        } else if !resident_matches_shipped_binary(&pong, binary.as_deref()) {
            Some("resident binary differs from shipped binary".to_owned())
        } else {
            None
        };
        let Some(reason) = outdated_reason else {
            return; // 健康:协议当前,且运行中的二进制就是随包二进制
        };
        let Some(binary) = binary else {
            eprintln!(
                "[multicc-gateway/cdpd] running daemon is outdated ({reason}) and no replacement binary found"
            );
            return;
        };
        if !retire_outdated(&paths.socket).await {
            eprintln!(
                "[multicc-gateway/cdpd] running daemon is outdated ({reason}) and did not stop; keeping existing process"
            );
            return;
        }
        eprintln!(
            "[multicc-gateway/cdpd] retired outdated daemon ({reason}); launching {}",
            binary.display()
        );
        start_and_confirm(&binary, &paths).await;
        return;
    }

    let current_exe = std::env::current_exe().ok();
    let Some(binary) = resolve_binary(
        &package_root,
        current_exe.as_deref(),
        non_empty_env("MULTICC_CDPD_BIN").as_deref(),
        non_empty_env("MULTICC_CDP_BIN").as_deref(),
    ) else {
        return;
    };
    start_and_confirm(&binary, &paths).await;
}

async fn start_and_confirm(binary: &Path, paths: &CdpdPaths) {
    if let Err(error) = spawn_detached(binary, paths) {
        eprintln!("[multicc-gateway/cdpd] start failed: {error}");
        return;
    }
    let deadline = Instant::now() + START_WAIT;
    while Instant::now() < deadline {
        if let Some(pong) = ping(&paths.socket).await {
            if is_healthy_pong(&pong) {
                let pid = pong["pid"].as_u64().unwrap_or(0);
                eprintln!("[multicc-gateway/cdpd] CDP gateway ready (pid {pid})");
                return;
            }
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
    eprintln!(
        "[multicc-gateway/cdpd] CDP gateway did not answer within {}ms; see {}",
        START_WAIT.as_millis(),
        paths.log.display()
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "multicc-cdpd-prov-{}-{tag}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn env_opt_out_checks_gateway_and_autostart_flags() {
        assert!(!is_disabled_env(None, None));
        assert!(!is_disabled_env(Some("1"), Some("1")));
        assert!(!is_disabled_env(Some(""), Some("")));
        assert!(is_disabled_env(Some("0"), None));
        assert!(is_disabled_env(Some(" 0 "), Some("1")));
        assert!(is_disabled_env(None, Some("0")));
        assert!(is_disabled_env(Some("1"), Some(" 0")));
    }

    #[test]
    fn protocol_version_parsing_handles_v3_v2_v1_and_errors() {
        assert_eq!(
            protocol_version_of(&json!({"ok": true, "protocol": PROTOCOL_VERSION})),
            Some(PROTOCOL_VERSION)
        );
        assert!(is_healthy_pong(
            &json!({"ok": true, "protocol": PROTOCOL_VERSION, "version": "0.4.1"})
        ));
        assert!(is_healthy_pong(
            &json!({"ok": true, "protocol": PROTOCOL_VERSION + 1})
        ));

        // Legacy protocol v1 pong had integer `version: 1` and no `protocol` field.
        assert_eq!(
            protocol_version_of(&json!({"ok": true, "version": 1})),
            Some(1)
        );
        assert!(!is_healthy_pong(&json!({"ok": true, "version": 1})));

        // Non-ok or malformed pongs are rejected.
        assert_eq!(
            protocol_version_of(&json!({"ok": false, "protocol": 2})),
            None
        );
        assert!(!is_healthy_pong(&json!({"ok": false, "protocol": 2})));
        assert_eq!(protocol_version_of(&json!({"ok": true})), None);
        assert_eq!(
            protocol_version_of(&json!({"ok": true, "version": "0.2.0"})),
            None
        );
    }

    /// A resident protocol-2 daemon still calls osascript itself, so macOS attributes the
    /// accessibility request to `multicc-gateway`. It must be retired at gateway boot even
    /// when its crate version is unchanged (the delegation shipped as 0.4.1 on both sides).
    #[test]
    fn pre_agent_daemon_is_outdated_even_at_same_crate_version() {
        let pong = json!({"ok": true, "protocol": 2, "version": "0.4.1"});
        assert_eq!(protocol_version_of(&pong), Some(2));
        assert!(!is_healthy_pong(&pong));
    }

    #[test]
    fn path_resolution_matches_cdpd_conventions() {
        let home = Path::new("/Users/alice");
        let default = resolve_paths_from(home, None, None, Some("alice"));
        assert_eq!(default.dir, PathBuf::from("/Users/alice/.multicc/cdpd"));
        assert_eq!(
            default.log,
            PathBuf::from("/Users/alice/.multicc/cdpd/cdpd.log")
        );
        if cfg!(windows) {
            assert_eq!(
                default.socket,
                PathBuf::from(r"\\.\pipe\multicc-cdpd-alice")
            );
        } else {
            assert_eq!(
                default.socket,
                PathBuf::from("/Users/alice/.multicc/cdpd/cdp.sock")
            );
        }

        let custom_dir = resolve_paths_from(home, Some("/var/tmp/my-cdpd"), None, Some("alice"));
        assert_eq!(custom_dir.dir, PathBuf::from("/var/tmp/my-cdpd"));
        if !cfg!(windows) {
            assert_eq!(
                custom_dir.socket,
                PathBuf::from("/var/tmp/my-cdpd/cdp.sock")
            );
        }

        let custom_sock = resolve_paths_from(
            home,
            Some("/var/tmp/my-cdpd"),
            Some("/tmp/short.sock"),
            Some("alice"),
        );
        assert_eq!(custom_sock.socket, PathBuf::from("/tmp/short.sock"));

        assert_eq!(sanitize_user("Zhang San"), "Zhang_San");
        assert_eq!(sanitize_user("a\\b"), "a_b");
        assert_eq!(sanitize_user(""), "default");
    }

    #[test]
    fn binary_resolution_checks_env_sibling_release_and_prebuilt_in_order() {
        let root = temp_dir("bins");
        let exe_dir = root.join("bin");
        let release_dir = root.join("native/target/release");
        let prebuilt_dir = root.join("native/prebuilt").join(platform_arch_dir());
        fs::create_dir_all(&exe_dir).unwrap();
        fs::create_dir_all(&release_dir).unwrap();
        fs::create_dir_all(&prebuilt_dir).unwrap();

        let fake_exe = exe_dir.join("multicc-gateway");
        let prebuilt_bin = prebuilt_dir.join(BIN_NAME);
        let release_bin = release_dir.join(BIN_NAME);
        let sibling_bin = exe_dir.join(BIN_NAME);
        let env_bin = root.join("custom-cdpd");

        fs::write(&prebuilt_bin, b"prebuilt").unwrap();
        assert_eq!(
            resolve_binary(&root, Some(&fake_exe), None, None),
            Some(prebuilt_bin.clone())
        );

        fs::write(&release_bin, b"release").unwrap();
        assert_eq!(
            resolve_binary(&root, Some(&fake_exe), None, None),
            Some(release_bin.clone())
        );

        fs::write(&sibling_bin, b"sibling").unwrap();
        assert_eq!(
            resolve_binary(&root, Some(&fake_exe), None, None),
            Some(sibling_bin.clone())
        );

        fs::write(&env_bin, b"env").unwrap();
        assert_eq!(
            resolve_binary(
                &root,
                Some(&fake_exe),
                Some(env_bin.to_str().unwrap()),
                None
            ),
            Some(env_bin)
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn daemon_env_strips_secrets_and_keeps_cdp_vars() {
        let filtered = filter_daemon_env([
            ("PATH", "/usr/bin"),
            ("HOME", "/Users/alice"),
            ("MULTICC_CDP_SOCK", "/tmp/cdp.sock"),
            ("ANTHROPIC_API_KEY", "sk-secret"),
            ("ACCESS_TOKEN", "tok-secret"),
        ]);
        assert_eq!(filtered.get("PATH").map(String::as_str), Some("/usr/bin"));
        assert_eq!(
            filtered.get("MULTICC_CDP_SOCK").map(String::as_str),
            Some("/tmp/cdp.sock")
        );
        assert!(!filtered.contains_key("ANTHROPIC_API_KEY"));
        assert!(!filtered.contains_key("ACCESS_TOKEN"));
    }

    #[test]
    fn daemon_env_uses_platform_key_comparison() {
        let env = filter_daemon_env([
            ("Path", "tools"),
            ("ComSpec", "cmd.exe"),
            ("Access_Token", "private"),
        ]);
        if cfg!(windows) {
            assert_eq!(env["PATH"], "tools");
            assert_eq!(env["COMSPEC"], "cmd.exe");
            assert_eq!(env.len(), 2);
        } else {
            assert!(env.is_empty());
        }
    }

    #[test]
    fn pong_binary_fingerprint_requires_object() {
        assert!(pong_binary_fingerprint(&json!({"binary": {"mtime": 1, "len": 2}})).is_some());
        assert!(pong_binary_fingerprint(&json!({"binary": null})).is_none());
        assert!(pong_binary_fingerprint(&json!({"binary": 42})).is_none());
        assert!(pong_binary_fingerprint(&json!({})).is_none());
    }

    #[test]
    fn resident_daemon_with_same_binary_is_kept() {
        let dir = temp_dir("same-bin");
        let bin = dir.join(BIN_NAME);
        fs::write(&bin, b"cdpd").unwrap();
        let pong = json!({
            "ok": true,
            "protocol": PROTOCOL_VERSION,
            "binary": file_fingerprint(&bin).unwrap(),
        });
        assert!(resident_matches_shipped_binary(&pong, Some(&bin)));
        // 没有候选二进制可比对/替换时,保持能工作的常驻进程。
        assert!(resident_matches_shipped_binary(&pong, None));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resident_daemon_with_stale_or_foreign_binary_is_replaced() {
        let dir = temp_dir("stale-bin");
        let bin = dir.join(BIN_NAME);
        fs::write(&bin, b"cdpd-new").unwrap();
        let shipped = file_fingerprint(&bin).unwrap();

        // 协议号相同,但常驻进程自报的是另一个二进制(旧构建/别的安装)。
        let foreign = json!({
            "mtime": shipped["mtime"].as_u64().unwrap() + 60,
            "len": shipped["len"],
        });
        let pong = json!({"ok": true, "protocol": PROTOCOL_VERSION, "binary": foreign});
        assert!(!resident_matches_shipped_binary(&pong, Some(&bin)));

        // 协议 3 但早于指纹字段的 daemon 同样视为过期。
        let legacy = json!({"ok": true, "protocol": PROTOCOL_VERSION});
        assert!(!resident_matches_shipped_binary(&legacy, Some(&bin)));
        let _ = fs::remove_dir_all(&dir);
    }
}

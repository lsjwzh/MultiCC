use crate::error::{MbError, MbResult};
use crate::main_chrome;
use crate::paths as P;
use crate::version::VERSION;
use regex::Regex;
use serde_json::{json, Value};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
#[cfg(unix)]
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::time::timeout;

pub const PING_TIMEOUT_MS: u64 = 5_000;
pub const CALL_TIMEOUT_MS: u64 = 120_000;
pub const STARTUP_GRACE_MS: u64 = 10_000;
pub const MAIN_STARTUP_TIMEOUT_S: f64 = 200.0;
pub const APPROVAL_HINT_AFTER_MS: u64 = 4_000;

fn next_req_id() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| (d.as_millis() as u64) % 1_000_000_000)
        .unwrap_or(1)
}

pub async fn request_once(socket_path: &Path, payload: &Value, timeout_ms: u64) -> MbResult<Value> {
    let path_str = socket_path.to_string_lossy().into_owned();
    let fut = async {
        #[cfg(unix)]
        {
            let stream = tokio::net::UnixStream::connect(socket_path)
                .await
                .map_err(|e| {
                    if e.kind() == std::io::ErrorKind::NotFound {
                        MbError::new("ipc", format!("no daemon socket at {path_str}"))
                    } else {
                        MbError::new("ipc", format!("connect {path_str}: {e}"))
                    }
                })?;
            let (reader, mut writer) = stream.into_split();
            let mut line = serde_json::to_string(payload)
                .map_err(|e| MbError::new("ipc", format!("serialize request: {e}")))?;
            line.push('\n');
            writer
                .write_all(line.as_bytes())
                .await
                .map_err(|e| MbError::new("ipc", format!("write {path_str}: {e}")))?;
            let mut br = BufReader::new(reader);
            let mut buf = String::new();
            let n = br
                .read_line(&mut buf)
                .await
                .map_err(|e| MbError::new("ipc", format!("read {path_str}: {e}")))?;
            if n == 0 {
                return Err(MbError::new(
                    "ipc",
                    "daemon closed the connection without answering",
                ));
            }
            serde_json::from_str::<Value>(buf.trim())
                .map_err(|_| MbError::new("ipc", "daemon sent malformed JSON"))
        }
        #[cfg(not(unix))]
        {
            let _ = (payload, path_str);
            Err(MbError::new(
                "ipc",
                "Unix socket IPC unavailable on this platform",
            ))
        }
    };
    timeout(Duration::from_millis(timeout_ms), fut)
        .await
        .map_err(|_| {
            MbError::new(
                "timeout",
                format!(
                    "no answer from {} within {timeout_ms}ms",
                    socket_path.display()
                ),
            )
        })?
}

pub async fn ping_once(name: &str) -> Option<Value> {
    let sock = P::socket_path(name).ok()?;
    let resp = request_once(&sock, &json!({ "id": 1, "cmd": "ping" }), PING_TIMEOUT_MS)
        .await
        .ok()?;
    if resp.get("ok") == Some(&Value::Bool(true)) {
        resp.get("result").cloned()
    } else {
        None
    }
}

pub async fn shutdown_once(name: &str, keep_chrome: bool) -> MbResult<Value> {
    let sock = P::socket_path(name)?;
    let resp = request_once(
        &sock,
        &json!({ "id": 1, "cmd": "shutdown", "args": { "keepChrome": keep_chrome } }),
        10_000,
    )
    .await?;
    unwrap_response(resp)
}

pub async fn wait_for_socket_gone(socket_path: &Path, timeout_ms: u64) -> bool {
    #[cfg(not(unix))]
    let _ = socket_path;
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    while Instant::now() < deadline {
        #[cfg(unix)]
        let connected = tokio::net::UnixStream::connect(socket_path).await.is_ok();
        #[cfg(not(unix))]
        let connected = false;
        if !connected {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

pub fn spawn_daemon(name: &str, options: &Value) -> MbResult<std::process::Child> {
    let exe = std::env::var_os("MULTICC_GATEWAY_BIN")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::current_exe().ok())
        .ok_or_else(|| MbError::new("spawn", "cannot determine multicc-gateway executable path"))?;

    let opts_str = serde_json::to_string(options).unwrap_or_else(|_| "{}".to_string());
    let mut cmd = Command::new(&exe);
    cmd.args(["mbrowser-daemon", name])
        .env("MBROWSER_DAEMON_OPTIONS", opts_str)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    }

    cmd.spawn()
        .map_err(|e| MbError::new("spawn", format!("failed to spawn mbrowser-daemon: {e}")))
}

pub fn startup_failure_from_log(name: &str) -> MbError {
    let log = P::log_path(name).unwrap_or_default();
    let text = std::fs::read_to_string(&log).unwrap_or_default();
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();

    static START_RE: OnceLock<Regex> = OnceLock::new();
    let start_re = START_RE.get_or_init(|| Regex::new(r"daemon start pid=\d+").unwrap());
    static BOOT_RE: OnceLock<Regex> = OnceLock::new();
    let boot_re = BOOT_RE.get_or_init(|| Regex::new(r"boot failed: ([a-z0-9_]+): (.*)$").unwrap());

    let mut from = 0usize;
    for (idx, line) in lines.iter().enumerate().rev() {
        if start_re.is_match(line) {
            from = idx;
            break;
        }
    }
    for line in lines[from..].iter().rev() {
        if let Some(cap) = boot_re.captures(line) {
            let code = cap.get(1).map(|m| m.as_str()).unwrap_or("daemon_died");
            let msg = cap.get(2).map(|m| m.as_str()).unwrap_or("startup failed");
            return MbError::new(code, format!("{msg} (daemon log: {})", log.display()));
        }
    }
    MbError::new(
        "daemon_died",
        format!("daemon exited during startup; see {}", log.display()),
    )
}

pub async fn ensure_daemon(name: &str, daemon_options: &Value) -> MbResult<Value> {
    let sock = P::socket_path(name)?;
    let mut ping = ping_once(name).await;
    if let Some(ref p) = ping {
        let running_ver = p.get("version").and_then(Value::as_str).unwrap_or("");
        if running_ver != VERSION {
            let _ = shutdown_once(name, true).await;
            let _ = wait_for_socket_gone(&sock, 5_000).await;
            ping = None;
        }
    }
    if let Some(p) = ping {
        return Ok(p);
    }

    let mut child = spawn_daemon(name, daemon_options)?;
    let pid = child.id();
    let startup_s = daemon_options
        .get("startupTimeout")
        .and_then(Value::as_f64)
        .unwrap_or_else(|| {
            if name == main_chrome::MAIN_NAME {
                MAIN_STARTUP_TIMEOUT_S
            } else {
                60.0
            }
        });
    let timeout_ms = (startup_s * 1000.0) as u64 + STARTUP_GRACE_MS;
    let started = Instant::now();
    let deadline = started + Duration::from_millis(timeout_ms);
    let mut printed_hint = false;

    while Instant::now() < deadline {
        if let Some(p) = ping_once(name).await {
            return Ok(p);
        }
        let exited = match child.try_wait() {
            Ok(Some(_)) => true,
            Ok(None) => !P::process_alive(pid),
            Err(_) => !P::process_alive(pid),
        };
        if exited {
            // One final check in case it finished binding right before exit check
            if let Some(p) = ping_once(name).await {
                return Ok(p);
            }
            return Err(startup_failure_from_log(name));
        }
        if name == main_chrome::MAIN_NAME
            && !printed_hint
            && started.elapsed() >= Duration::from_millis(APPROVAL_HINT_AFTER_MS)
        {
            printed_hint = true;
            eprintln!(
                "mbrowser: connecting to the everyday Chrome — if Chrome shows \"Allow remote debugging?\", the user has to click Allow once (later commands reuse that approval)"
            );
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let log = P::log_path(name).unwrap_or_default();
    Err(MbError::new(
        "daemon_timeout",
        format!(
            "daemon did not answer within {timeout_ms}ms; see {}",
            log.display()
        ),
    ))
}

pub fn unwrap_response(resp: Value) -> MbResult<Value> {
    if resp.get("ok") == Some(&Value::Bool(true)) {
        return Ok(resp.get("result").cloned().unwrap_or_else(|| json!({})));
    }
    let err = resp.get("error");
    let code = err
        .and_then(|e| e.get("code"))
        .and_then(Value::as_str)
        .unwrap_or("internal");
    let message = err
        .and_then(|e| e.get("message"))
        .and_then(Value::as_str)
        .unwrap_or("daemon request failed");
    if let Some(details) = err.and_then(|e| e.get("details")).cloned() {
        return Err(MbError::with_details(code, message, details));
    }
    Err(MbError::new(code, message))
}

pub async fn call(
    name: &str,
    cmd: &str,
    args: Value,
    tab: Option<&str>,
    owner: Option<&str>,
    daemon_options: Option<&Value>,
    timeout_ms: Option<u64>,
) -> MbResult<Value> {
    let default_opts = json!({});
    let _ = ensure_daemon(name, daemon_options.unwrap_or(&default_opts)).await?;
    let sock = P::socket_path(name)?;
    let eff_owner = owner
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(crate::isolation::session_owner);
    let mut payload = json!({
        "id": next_req_id(),
        "cmd": cmd,
        "args": args,
        "owner": eff_owner,
    });
    if let Some(t) = tab.filter(|s| !s.is_empty()) {
        payload["tab"] = json!(t);
    }
    let resp = request_once(&sock, &payload, timeout_ms.unwrap_or(CALL_TIMEOUT_MS)).await?;
    unwrap_response(resp)
}

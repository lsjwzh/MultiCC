use crate::error::{MbError, MbResult};
use regex::Regex;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::time::timeout;

pub const PROTOCOL_VERSION: u64 = 2;
pub const APPROVAL_TIMEOUT_MS: u64 = 190_000;
pub const MAIN_LANE_TTL_S: u64 = 600;

pub fn bin_name() -> &'static str {
    if cfg!(windows) {
        "multicc-cdpd.exe"
    } else {
        "multicc-cdpd"
    }
}

#[derive(Debug, Clone)]
pub struct CdpdPaths {
    pub dir: PathBuf,
    pub socket: String,
    pub log: PathBuf,
}

fn sanitize_user(raw: &str) -> String {
    let out: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if out.is_empty() {
        "default".to_string()
    } else {
        out
    }
}

pub fn cdpd_paths(env: &HashMap<String, String>) -> CdpdPaths {
    let base = if cfg!(windows) {
        env.get("USERPROFILE")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(crate::paths::home_dir)
    } else {
        env.get("HOME")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(crate::paths::home_dir)
    };
    let dir = env
        .get("MULTICC_CDP_DIR")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| base.join(".multicc").join("cdpd"));
    let socket = env
        .get("MULTICC_CDP_SOCK")
        .filter(|s| !s.is_empty())
        .cloned()
        .unwrap_or_else(|| {
            if cfg!(windows) {
                let user = env
                    .get("USERNAME")
                    .or_else(|| env.get("USER"))
                    .map(String::as_str)
                    .unwrap_or("default");
                format!(r"\\.\pipe\multicc-cdpd-{}", sanitize_user(user))
            } else {
                dir.join("cdp.sock").to_string_lossy().into_owned()
            }
        });
    let log = dir.join("cdpd.log");
    CdpdPaths { dir, socket, log }
}

pub fn redact(url: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"/cdp/[^/?#]+").unwrap());
    re.replace_all(url, "/cdp/<token>").into_owned()
}

pub fn refusal_from_close(reason: &str) -> Option<MbError> {
    let trimmed = reason.trim();
    if !trimmed.starts_with('{') {
        return None;
    }
    let body: Value = serde_json::from_str(trimmed).ok()?;
    if body.get("ok") != Some(&Value::Bool(false)) {
        return None;
    }
    let raw_err = body.get("error").and_then(Value::as_str)?;
    let code = raw_err.replace('-', "_");
    let detail = body
        .get("detail")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(raw_err);
    let retry = body
        .get("retryAfterMs")
        .and_then(Value::as_f64)
        .filter(|ms| *ms > 0.0)
        .map(|ms| format!(" (retry after {}s)", (ms / 1000.0).ceil() as u64))
        .unwrap_or_default();
    let advice = match raw_err {
        "chrome_rejected" => {
            Some("the user declined \"Allow remote debugging\" in Chrome; ask them before trying again")
        }
        "chrome_approval_timeout" => {
            Some("nobody answered Chrome's \"Allow remote debugging?\" dialog; ask the user to click Allow, then retry")
        }
        "chrome_cooldown" => {
            Some("Chrome refused or timed out recently; do not loop — ask the user, then retry after the cooldown")
        }
        "chrome_unavailable" => {
            Some("the main Chrome is not listening for DevTools (closed, or remote debugging is off)")
        }
        "cdp-upstream-closed" | "cdp_upstream_closed" => {
            Some("the connection to the main Chrome dropped (Chrome quit or restarted); the next command reconnects")
        }
        "cdp-lane-released" | "cdp_lane_released" => {
            Some("this caller's gateway lane was released; the next command reconnects")
        }
        _ => None,
    };
    let msg = match advice {
        Some(a) => format!("{detail}{retry} — {a}"),
        None => format!("{detail}{retry}"),
    };
    Some(MbError::with_details(code, msg, json!({ "gateway": body })))
}

pub fn endpoint_url(
    base: &str,
    active_port: Option<&str>,
    ws_url: Option<&str>,
    lane: Option<&str>,
    ttl_seconds: Option<f64>,
) -> String {
    let mut query: Vec<String> = Vec::new();
    if let Some(ws) = ws_url.filter(|s| !s.is_empty()) {
        query.push(format!("ws={}", urlencoding_component(ws)));
    } else {
        let ap = active_port.unwrap_or("default");
        query.push(format!("activePort={}", urlencoding_component(ap)));
    }
    if let Some(l) = lane.filter(|s| !s.is_empty()) {
        query.push(format!("lane={}", urlencoding_component(l)));
    }
    if let Some(ttl) = ttl_seconds {
        let secs = ttl.round().max(1.0) as u64;
        query.push(format!("ttl={secs}"));
    }
    let sep = if base.contains('?') { '&' } else { '?' };
    format!("{base}{sep}{}", query.join("&"))
}

fn urlencoding_component(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

pub fn binary_candidates(env: &HashMap<String, String>) -> Vec<PathBuf> {
    let name = bin_name();
    let mut out: Vec<PathBuf> = Vec::new();
    if let Some(p) = env.get("MULTICC_CDP_BIN").filter(|s| !s.is_empty()) {
        out.push(PathBuf::from(p));
    }
    if let Some(gw) = env.get("MULTICC_GATEWAY_BIN").filter(|s| !s.is_empty()) {
        if let Some(parent) = Path::new(gw).parent() {
            out.push(parent.join(name));
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            let cand = parent.join(name);
            if !out.contains(&cand) {
                out.push(cand);
            }
        }
    }
    if let Some(addon) = env.get("MULTICC_RUST_ADDON").filter(|s| !s.is_empty()) {
        if let Some(parent) = Path::new(addon).parent() {
            let cand = parent.join(name);
            if !out.contains(&cand) {
                out.push(cand);
            }
        }
    }
    if let Some(path_var) = env.get("PATH") {
        for dir in std::env::split_paths(path_var) {
            let cand = dir.join(name);
            if cand.is_file() && !out.contains(&cand) {
                out.push(cand);
            }
        }
    }
    out
}

pub fn locate_binary(env: &HashMap<String, String>) -> Option<PathBuf> {
    binary_candidates(env).into_iter().find(|p| p.is_file())
}

pub async fn control_request(
    env: &HashMap<String, String>,
    payload: &Value,
    timeout_ms: u64,
) -> Option<Value> {
    let paths = cdpd_paths(env);
    let fut = async {
        #[cfg(unix)]
        {
            let stream = tokio::net::UnixStream::connect(&paths.socket).await.ok()?;
            let (reader, mut writer) = stream.into_split();
            let mut line = serde_json::to_string(payload).ok()?;
            line.push('\n');
            writer.write_all(line.as_bytes()).await.ok()?;
            let mut buf = String::new();
            let mut br = BufReader::new(reader);
            let n = br.read_line(&mut buf).await.ok()?;
            if n == 0 {
                return None;
            }
            serde_json::from_str::<Value>(buf.trim()).ok()
        }
        #[cfg(windows)]
        {
            use tokio::net::windows::named_pipe::ClientOptions;
            let client = ClientOptions::new().open(&paths.socket).ok()?;
            let (reader, mut writer) = tokio::io::split(client);
            let mut line = serde_json::to_string(payload).ok()?;
            line.push('\n');
            writer.write_all(line.as_bytes()).await.ok()?;
            let mut buf = String::new();
            let mut br = BufReader::new(reader);
            let n = br.read_line(&mut buf).await.ok()?;
            if n == 0 {
                return None;
            }
            serde_json::from_str::<Value>(buf.trim()).ok()
        }
    };
    timeout(Duration::from_millis(timeout_ms), fut).await.ok()?
}

pub async fn ping(env: &HashMap<String, String>) -> Option<Value> {
    let reply = control_request(env, &json!({ "op": "ping" }), 1500).await?;
    if reply.get("ok") == Some(&Value::Bool(true)) {
        Some(reply)
    } else {
        None
    }
}

pub async fn base_endpoint(env: &HashMap<String, String>) -> MbResult<String> {
    if env
        .get("MULTICC_CDP_GATEWAY")
        .map(|s| s.trim() == "0")
        .unwrap_or(false)
    {
        return Err(MbError::new(
            "gateway_disabled",
            "MULTICC_CDP_GATEWAY=0 turns the CDP gateway off, and the main Chrome is only ever driven through it",
        ));
    }

    if let Some(reply) = control_request(env, &json!({ "op": "endpoint" }), 1500).await {
        if reply.get("ok") == Some(&Value::Bool(true)) {
            if let Some(url) = reply.get("url").and_then(Value::as_str) {
                return Ok(url.split('?').next().unwrap_or(url).to_string());
            }
        }
    }

    let Some(binary) = locate_binary(env) else {
        return Err(MbError::new(
            "gateway_unavailable",
            "the MultiCC CDP gateway (multicc-cdpd) is not running and its binary was not found (looked at $MULTICC_CDP_BIN, next to $MULTICC_GATEWAY_BIN/$MULTICC_RUST_ADDON, and PATH). Run mbrowser inside a MultiCC session or point MULTICC_CDP_BIN at multicc-cdpd.",
        ));
    };

    let paths = cdpd_paths(env);
    let mut cmd = Command::new(&binary);
    cmd.args(["endpoint", "--active-port", "default"]);
    cmd.envs(env);
    let out = timeout(Duration::from_millis(20_000), cmd.output())
        .await
        .map_err(|_| {
            MbError::new(
                "gateway_unavailable",
                format!(
                    "multicc-cdpd timed out while starting (log: {})",
                    paths.log.display()
                ),
            )
        })?
        .map_err(|e| {
            MbError::new(
                "gateway_unavailable",
                format!(
                    "failed to run {}: {e} (log: {})",
                    binary.display(),
                    paths.log.display()
                ),
            )
        })?;

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let last_line = stdout
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");

    if out.status.success() && last_line.starts_with("ws://") {
        return Ok(last_line.split('?').next().unwrap_or(last_line).to_string());
    }

    let detail = serde_json::from_str::<Value>(last_line)
        .ok()
        .and_then(|v| {
            v.get("detail")
                .or_else(|| v.get("error"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| {
            let s = stderr.trim();
            if !s.is_empty() {
                s.to_string()
            } else if !last_line.is_empty() {
                last_line.to_string()
            } else {
                format!("exit status {}", out.status)
            }
        });

    Err(MbError::new(
        "gateway_unavailable",
        format!(
            "multicc-cdpd could not supply an endpoint: {detail} (log: {})",
            paths.log.display()
        ),
    ))
}

pub async fn main_endpoint(
    env: &HashMap<String, String>,
    lane: Option<&str>,
    ttl_seconds: Option<f64>,
) -> MbResult<String> {
    let base = base_endpoint(env).await?;
    Ok(endpoint_url(
        &base,
        Some("default"),
        None,
        lane,
        ttl_seconds,
    ))
}

pub async fn browser_endpoint(
    env: &HashMap<String, String>,
    ws_url: &str,
    lane: Option<&str>,
    ttl_seconds: Option<f64>,
) -> MbResult<String> {
    let base = base_endpoint(env).await?;
    if ws_url.starts_with("pipe://") {
        let supported = ping(env)
            .await
            .and_then(|p| {
                p.get("capabilities").and_then(Value::as_array).map(|arr| {
                    arr.iter()
                        .any(|v| v.as_str() == Some("browser-control-pipe-v1"))
                })
            })
            .unwrap_or(false);
        if !supported {
            return Err(MbError::new(
                "gateway_upgrade_required",
                "the running MultiCC gateway does not support isolation control pipes yet; update MultiCC and restart it manually. Keep this account in its isolation environment; do not fall back to the everyday Chrome.",
            ));
        }
    }
    Ok(endpoint_url(&base, None, Some(ws_url), lane, ttl_seconds))
}

pub async fn inspect(env: &HashMap<String, String>) -> Value {
    let paths = cdpd_paths(env);
    let binary = locate_binary(env);
    let pong = ping(env).await;
    json!({
        "running": pong.is_some(),
        "pid": pong.as_ref().and_then(|p| p.get("pid")).cloned().unwrap_or(Value::Null),
        "version": pong.as_ref().and_then(|p| p.get("version")).cloned().unwrap_or(Value::Null),
        "protocol": pong.as_ref().and_then(|p| p.get("protocol")).cloned().unwrap_or(Value::Null),
        "capabilities": pong.as_ref().and_then(|p| p.get("capabilities")).cloned().unwrap_or(json!([])),
        "socket": paths.socket,
        "log": paths.log.to_string_lossy(),
        "binary": binary.map(|p| p.to_string_lossy().into_owned()),
    })
}

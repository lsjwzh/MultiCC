//! macOS 上自动点掉 Chrome 的「允许远程调试」授权框。
//!
//! 背景：Chrome 对运行时开启的调试按**每条 WebSocket** 弹一次授权框，网关重连时
//! 用户就得再点一次。这里在等握手的窗口期内经 Unix socket 委托给常驻的
//! **MultiCC Agent**（`approve-cdp-dialog` op）查找并按下「允许」按钮：
//! 所有辅助功能权限严格收口在 `MultiCC Agent.app` 一个已签名应用里，绝不由
//! `multicc-cdpd` 自己调用 `osascript`/System Events，避免 macOS TCC 把权限
//! 归属到父服务 `multicc-gateway` 头上。
//!
//! 委托失败（Agent 未运行、未授辅助功能权限、旧版 Agent 尚不支持该 op、或未找到
//! 弹窗）时不做额外副作用，原有「等用户亲手点 / 超时退避」的路径完全不变。
//!
//! 只在 macOS 且上游是 `ws://`（pipe:// 是隔离实例的私有通道，本来就不弹窗）时
//! 由 [`upstream`] 在等待建连期间拉起，建连有了结果（成功/失败/超时）立即停。

#[cfg(target_os = "macos")]
use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use std::time::Duration;

#[cfg(target_os = "macos")]
use serde_json::{json, Value};
#[cfg(target_os = "macos")]
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
#[cfg(target_os = "macos")]
use tokio::net::UnixStream;

/// 首次尝试前的等待：弹窗本身出现也要一点时间。只被 macOS 实现引用。
#[cfg(target_os = "macos")]
const FIRST_TRY_DELAY: Duration = Duration::from_millis(700);
/// 两次尝试的间隔。授权框是模态的，一直等到握手超时为止。只被 macOS 实现引用。
#[cfg(target_os = "macos")]
const TRY_INTERVAL: Duration = Duration::from_millis(1200);
/// 单次经 `agent.sock` 请求 MultiCC Agent 的超时。
#[cfg(target_os = "macos")]
const AGENT_CALL_TIMEOUT: Duration = Duration::from_secs(4);
/// 单行响应上限，防止异常对端塞爆内存。
#[cfg(target_os = "macos")]
const MAX_REPLY_BYTES: usize = 64 * 1024;
/// 默认目标浏览器：专用/隔离实例启动时自带调试开关，不弹这个框。
#[cfg(target_os = "macos")]
const TARGET_PROCESS: &str = "Google Chrome";

/// 在等待建连期间周期性尝试委托 MultiCC Agent 点「允许」。返回的 handle 由调用方 abort。
/// 非 macOS 或 pipe:// 上游返回 None（调用方已经按这两个条件过滤，这里兜底）。
pub fn spawn(url: String) -> Option<tokio::task::JoinHandle<()>> {
    if url.starts_with("pipe://") || url.starts_with("extension://") {
        return None;
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = url;
        None
    }
    #[cfg(target_os = "macos")]
    Some(tokio::spawn(async move {
        tokio::time::sleep(FIRST_TRY_DELAY).await;
        let Some(socket) = resolve_agent_socket() else {
            crate::log!(
                "[{url}] auto-approve unavailable: MultiCC Agent socket path could not be resolved; falling back to manual Allow"
            );
            return;
        };
        let mut logged_error = false;
        loop {
            match request_agent_approve(&socket, TARGET_PROCESS).await {
                ClickOutcome::Clicked => {
                    crate::log!(
                        "[{url}] auto-approved the remote-debugging dialog via MultiCC Agent"
                    );
                    return;
                }
                ClickOutcome::NoDialog => {}
                ClickOutcome::NoAccessibility => {
                    // MultiCC Agent 尚未获辅助功能权限时重试没有意义，停下来把舞台还给用户。
                    crate::log!(
                        "[{url}] auto-approve unavailable: MultiCC Agent lacks accessibility permission; falling back to manual Allow"
                    );
                    return;
                }
                ClickOutcome::Unsupported => {
                    crate::log!(
                        "[{url}] auto-approve unavailable: MultiCC Agent does not support approve-cdp-dialog yet (restart MultiCC to update Agent); falling back to manual Allow"
                    );
                    return;
                }
                ClickOutcome::AgentUnavailable(detail) => {
                    crate::log!(
                        "[{url}] auto-approve unavailable: MultiCC Agent unreachable ({detail}); falling back to manual Allow"
                    );
                    return;
                }
                ClickOutcome::Error(error) => {
                    if !logged_error {
                        crate::log!("[{url}] auto-approve attempt failed: {error}");
                        logged_error = true;
                    }
                }
            }
            tokio::time::sleep(TRY_INTERVAL).await;
        }
    }))
}

#[cfg(target_os = "macos")]
#[derive(Debug, PartialEq, Eq)]
enum ClickOutcome {
    Clicked,
    NoDialog,
    NoAccessibility,
    Unsupported,
    AgentUnavailable(String),
    Error(String),
}

#[cfg(target_os = "macos")]
fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|s| !s.is_empty())
}

#[cfg(target_os = "macos")]
fn resolve_agent_socket_from(
    sock_env: Option<&str>,
    dir_env: Option<&str>,
    home_env: Option<&str>,
) -> Option<PathBuf> {
    if let Some(sock) = non_empty(sock_env) {
        return Some(PathBuf::from(sock));
    }
    if let Some(dir) = non_empty(dir_env) {
        return Some(PathBuf::from(dir).join("agent.sock"));
    }
    non_empty(home_env).map(|home| {
        PathBuf::from(home)
            .join(".multicc")
            .join("agent")
            .join("agent.sock")
    })
}

#[cfg(target_os = "macos")]
fn resolve_agent_socket() -> Option<PathBuf> {
    let sock = std::env::var("MULTICC_AGENT_SOCK").ok();
    let dir = std::env::var("MULTICC_AGENT_DIR").ok();
    let home = std::env::var("HOME").ok();
    resolve_agent_socket_from(sock.as_deref(), dir.as_deref(), home.as_deref())
}

#[cfg(target_os = "macos")]
fn classify_agent_reply(reply: &Value) -> ClickOutcome {
    if reply.get("ok") == Some(&Value::Bool(true)) {
        return match reply.get("status").and_then(Value::as_str) {
            Some("clicked") => ClickOutcome::Clicked,
            Some("no-dialog") => ClickOutcome::NoDialog,
            other => ClickOutcome::Error(format!("unexpected agent status: {other:?}")),
        };
    }
    let reason = reply.get("reason").and_then(Value::as_str).unwrap_or("");
    let error = reply.get("error").and_then(Value::as_str).unwrap_or("");
    if reason == "accessibility-not-granted" || error.contains("accessibility-not-granted") {
        return ClickOutcome::NoAccessibility;
    }
    if error.starts_with("unknown op") {
        return ClickOutcome::Unsupported;
    }
    let message = if !error.is_empty() {
        error.to_string()
    } else if !reason.is_empty() {
        reason.to_string()
    } else {
        "agent returned ok=false".to_string()
    };
    ClickOutcome::Error(message)
}

/// 经 `agent.sock` 委托 MultiCC Agent 查找并点击 Chrome 的远程调试授权按钮。
#[cfg(target_os = "macos")]
async fn request_agent_approve(socket: &Path, process: &str) -> ClickOutcome {
    let exchange = async {
        let mut stream = UnixStream::connect(socket)
            .await
            .map_err(|err| ClickOutcome::AgentUnavailable(err.to_string()))?;
        let mut payload = serde_json::to_string(&json!({
            "op": "approve-cdp-dialog",
            "process": process,
        }))
        .map_err(|err| ClickOutcome::Error(err.to_string()))?;
        payload.push('\n');
        stream
            .write_all(payload.as_bytes())
            .await
            .map_err(|err| ClickOutcome::Error(err.to_string()))?;
        let mut reader = BufReader::new(stream);
        let mut line = Vec::new();
        loop {
            let mut chunk = Vec::new();
            let n = reader
                .read_until(b'\n', &mut chunk)
                .await
                .map_err(|err| ClickOutcome::Error(err.to_string()))?;
            if n == 0 {
                return Err(ClickOutcome::Error("agent closed connection".to_string()));
            }
            line.extend_from_slice(&chunk);
            if line.len() > MAX_REPLY_BYTES {
                return Err(ClickOutcome::Error("agent reply too large".to_string()));
            }
            if line.ends_with(b"\n") {
                break;
            }
        }
        let reply: Value = serde_json::from_slice(&line)
            .map_err(|err| ClickOutcome::Error(format!("invalid agent json: {err}")))?;
        Ok(classify_agent_reply(&reply))
    };

    match tokio::time::timeout(AGENT_CALL_TIMEOUT, exchange).await {
        Ok(Ok(outcome)) | Ok(Err(outcome)) => outcome,
        Err(_) => ClickOutcome::Error("agent request timed out".to_string()),
    }
}

/// 建连一有了结果就停掉自动点击。用 Drop 包住，覆盖 run() 的所有提前返回路径。
pub struct AbortOnDrop(Option<tokio::task::AbortHandle>);

impl AbortOnDrop {
    pub fn new(handle: Option<tokio::task::JoinHandle<()>>) -> Self {
        Self(handle.map(|h| h.abort_handle()))
    }
}

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipe_upstreams_never_spawn() {
        assert!(spawn("pipe:///tmp/x.sock".to_string()).is_none());
        assert!(spawn("extension://bridge".to_string()).is_none());
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn non_macos_never_spawns() {
        assert!(spawn("ws://127.0.0.1:9222/x".to_string()).is_none());
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn guard_aborts_task() {
        let handle = spawn("ws://127.0.0.1:9222/x".to_string()).expect("macOS spawns");
        let aborted = handle.abort_handle();
        aborted.abort();
        assert!(handle.await.unwrap_err().is_cancelled());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn resolve_agent_socket_precedence() {
        assert_eq!(
            resolve_agent_socket_from(Some("/custom/a.sock"), Some("/dir"), Some("/home/u")),
            Some(PathBuf::from("/custom/a.sock"))
        );
        assert_eq!(
            resolve_agent_socket_from(Some("  "), Some("/dir"), Some("/home/u")),
            Some(PathBuf::from("/dir/agent.sock"))
        );
        assert_eq!(
            resolve_agent_socket_from(None, None, Some("/home/u")),
            Some(PathBuf::from("/home/u/.multicc/agent/agent.sock"))
        );
        assert_eq!(resolve_agent_socket_from(None, None, None), None);
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn request_agent_approve_delegates_over_unix_socket() {
        use tokio::net::UnixListener;

        let dir =
            std::env::temp_dir().join(format!("multicc-cdpd-approve-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("agent.sock");
        let listener = UnixListener::bind(&sock).unwrap();

        let server = tokio::spawn(async move {
            let replies = [
                json!({ "ok": true, "status": "no-dialog" }),
                json!({ "ok": true, "status": "clicked", "process": "Google Chrome" }),
                json!({ "ok": false, "reason": "accessibility-not-granted", "error": "grant Accessibility to MultiCC Agent" }),
                json!({ "ok": false, "error": "unknown op: approve-cdp-dialog" }),
            ];
            let mut seen_requests = Vec::new();
            for reply in replies {
                let (stream, _) = listener.accept().await.unwrap();
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                reader.read_line(&mut line).await.unwrap();
                seen_requests.push(serde_json::from_str::<Value>(&line).unwrap());
                let mut stream = reader.into_inner();
                let mut out = serde_json::to_string(&reply).unwrap();
                out.push('\n');
                stream.write_all(out.as_bytes()).await.unwrap();
            }
            seen_requests
        });

        assert_eq!(
            request_agent_approve(&sock, "Google Chrome").await,
            ClickOutcome::NoDialog
        );
        assert_eq!(
            request_agent_approve(&sock, "Google Chrome").await,
            ClickOutcome::Clicked
        );
        assert_eq!(
            request_agent_approve(&sock, "Google Chrome").await,
            ClickOutcome::NoAccessibility
        );
        assert_eq!(
            request_agent_approve(&sock, "Google Chrome").await,
            ClickOutcome::Unsupported
        );

        let requests = server.await.unwrap();
        assert_eq!(requests.len(), 4);
        for req in requests {
            assert_eq!(req["op"], "approve-cdp-dialog");
            assert_eq!(req["process"], "Google Chrome");
        }

        let missing = dir.join("missing.sock");
        assert!(matches!(
            request_agent_approve(&missing, "Google Chrome").await,
            ClickOutcome::AgentUnavailable(_)
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

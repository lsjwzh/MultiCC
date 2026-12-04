//! CLI-agnostic Client 侧借道 WebSocket 公共引擎。
//!
//! 复用于 `agy`、Claude Code、Codex 借道客户端：
//! - 统一 `ws://` / `wss://` 拨号与认证拒绝识别（含 `302 /login` 判撤回）；
//! - 统一处理 Host 回传的 `host_exec_req`（转发至本机 `127.0.0.1:<port>` host-exec 守护）
//!   与 `router_tool_req` / `router_tool_abort`（仅转发至 Client 本地环回 MultiCC
//!   `/api/internal/router-tools/<tool>`，并原地注入 Client 真实 `MULTICC_ROUTER_CAPABILITY`，
//!   绝不把 capability 发往 Host，绝不跟随重定向）。

use std::collections::HashMap;
use std::future::Future;
use std::ops::ControlFlow;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use multicc_core::agy_remote::FILE_MODE_REMOTE_MCP;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, Mutex};
use tokio::task::AbortHandle;
use tokio_tungstenite::{
    tungstenite::{
        client::IntoClientRequest,
        http::header::{HeaderValue, AUTHORIZATION},
        protocol::WebSocketConfig,
        Error as WsError, Message,
    },
    WebSocketStream,
};

use crate::cli_relay_bridge::{is_valid_router_tool_name, MAX_WS_PAYLOAD};
use crate::cli_relay_mcp_tunnel::ClientMcpManager;
use crate::host_exec::{generate_token, start_host_exec_server, HostExecServerConfig};
use crate::router_mcp::{loopback_endpoint, CAPABILITY_HEADER, TOOL_PATH};
use crate::ws_machines::Io;

const DIAL_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone, Copy)]
pub(crate) enum RelayCli {
    Agy,
    Claude,
    Codex,
}

impl RelayCli {
    fn label(self) -> &'static str {
        match self {
            Self::Agy => "反重力",
            Self::Claude => "Claude",
            Self::Codex => "Codex",
        }
    }

    fn endpoint(self) -> &'static str {
        match self {
            Self::Agy => "turn",
            Self::Claude | Self::Codex => "cli-turn",
        }
    }

    fn is_terminal(self, event: &Value) -> bool {
        match self {
            Self::Agy => event["event"] == "result",
            Self::Claude => multicc_core::chat_turn_host::is_turn_result(event),
            Self::Codex => event["method"] == "turn/completed",
        }
    }
}

pub(crate) struct RelayTurn<'a> {
    pub cli: RelayCli,
    pub base_url: &'a str,
    pub token: &'a str,
    pub cwd: &'a Path,
    pub prompt: &'a str,
    pub start: Value,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct RelayWriterTurn {
    turn_id: String,
    route_attempt_id: String,
}

impl RelayWriterTurn {
    pub(crate) fn new(turn_id: &str, route_attempt_id: &str) -> Self {
        Self {
            turn_id: turn_id.to_owned(),
            route_attempt_id: route_attempt_id.to_owned(),
        }
    }

    pub(crate) fn read(frame: &Value) -> Option<Self> {
        let value: Self = serde_json::from_value(frame.get("writerTurn")?.clone()).ok()?;
        let valid_id = multicc_core::turn_ledger_contract::valid_id;
        (value.turn_id.starts_with("turn_")
            && value.route_attempt_id.starts_with("attempt_")
            && valid_id(&value.turn_id)
            && valid_id(&value.route_attempt_id))
        .then_some(value)
    }

    pub(crate) fn matches_frame(&self, frame: &Value) -> bool {
        Self::read(frame).as_ref() == Some(self)
    }
}

#[derive(Debug)]
pub enum RelayTurnError {
    Cancelled,
    Failed(String),
    DisconnectedAfterResult,
}

pub(crate) enum RelayCompletion {
    Exited(i32),
    WaitingForUser,
}

/// Run the same relay stream for the gateway and the standalone CLI wrappers.
/// The caller supplies the capability bound to this turn. Only its metadata
/// is serialized in the WebSocket start frame.
pub(crate) async fn run_relay_turn<F, Fut>(
    turn: RelayTurn<'_>,
    router: Option<LocalRouterConfig>,
    cancel: impl Future<Output = ()>,
    mut emit: F,
) -> Result<i32, RelayTurnError>
where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = Result<(), String>>,
{
    let mut writer_stopped = true;
    relay_turn(
        turn,
        router,
        None,
        cancel,
        |line| {
            let emitted = emit(line);
            async move { emitted.await.map(|()| ControlFlow::Continue(())) }
        },
        || std::future::ready(Ok(())),
        &mut writer_stopped,
    )
    .await
    .and_then(|result| match result {
        RelayCompletion::Exited(code) => Ok(code),
        RelayCompletion::WaitingForUser => Err(RelayTurnError::Failed(
            "Unexpected question stop in compatibility relay".into(),
        )),
    })
}

pub(crate) async fn run_bound_relay_turn<F, Fut>(
    turn: RelayTurn<'_>,
    router: Option<LocalRouterConfig>,
    writer_turn: &RelayWriterTurn,
    cancel: impl Future<Output = ()>,
    emit: F,
    starting: impl Future<Output = Result<(), String>>,
) -> (Result<RelayCompletion, RelayTurnError>, bool)
where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = Result<ControlFlow<()>, String>>,
{
    let mut writer_stopped = true;
    let result = relay_turn(
        turn,
        router,
        Some(writer_turn),
        cancel,
        emit,
        || starting,
        &mut writer_stopped,
    )
    .await;
    (result, writer_stopped)
}

async fn relay_turn<F, Fut, Starting, StartFuture>(
    turn: RelayTurn<'_>,
    router: Option<LocalRouterConfig>,
    writer_turn: Option<&RelayWriterTurn>,
    cancel: impl Future<Output = ()>,
    mut emit: F,
    starting: Starting,
    writer_stopped: &mut bool,
) -> Result<RelayCompletion, RelayTurnError>
where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = Result<ControlFlow<()>, String>>,
    Starting: FnOnce() -> StartFuture,
    StartFuture: Future<Output = Result<(), String>>,
{
    use RelayTurnError::{Cancelled, DisconnectedAfterResult, Failed};
    let require_exit_proof = writer_turn.is_some();

    if router.as_ref().is_some_and(|context| !context.is_valid()) {
        return Err(Failed("借道回合 Router MCP 上下文无效".into()));
    }
    let label = turn.cli.label();
    let url = build_ws_relay_url(turn.base_url, turn.cli.endpoint()).map_err(Failed)?;
    let cwd = turn.cwd.to_path_buf();
    let prompt = turn.prompt.to_owned();
    let prepared = tokio::task::spawn_blocking(move || {
        (
            crate::cli_relay_attachments::collect_prompt_image_attachments(&prompt, &cwd),
            crate::cli_relay_skills::collect_client_skills(&cwd),
            crate::cli_relay_mcp_tunnel::discover_client_mcp_servers(&cwd),
        )
    });
    tokio::pin!(cancel);
    let (attachments, skills, specs) = tokio::select! {
        _ = &mut cancel => return Err(Cancelled),
        result = prepared => result.map_err(|err| Failed(format!("读取借道工作区配置失败：{err}")))?,
    };
    let ws = tokio::select! {
        _ = &mut cancel => return Err(Cancelled),
        result = dial_relay_ws(&url, turn.token, label) => result.map_err(Failed)?,
    };
    let local_token = generate_token().map_err(Failed)?;
    let local_root = turn.cwd.to_string_lossy().into_owned();
    let mcp =
        (!specs.is_empty()).then(|| Arc::new(ClientMcpManager::new(specs, turn.cwd.to_path_buf())));
    let mut start = turn.start;
    let fields = start
        .as_object_mut()
        .ok_or_else(|| Failed("借道启动帧格式无效".into()))?;
    fields.insert("type".into(), json!("start"));
    fields.insert("prompt".into(), json!(turn.prompt));
    fields.insert("localRoot".into(), json!(local_root));
    fields.insert("localOs".into(), json!(std::env::consts::OS));
    if !attachments.is_empty() {
        fields.insert("attachments".into(), json!(attachments));
    }
    if !skills.is_empty() {
        fields.insert("skills".into(), json!(skills));
    }
    if let Some(manager) = &mcp {
        fields.insert("mcpServers".into(), json!(manager.server_names()));
    }
    if let Some(context) = &router {
        fields.insert("routerContext".into(), context.to_start_frame_json());
    }
    if let Some(writer_turn) = writer_turn {
        fields.insert("writerTurn".into(), json!(writer_turn));
    }

    let (local_addr, server) = start_host_exec_server(HostExecServerConfig {
        local_root: turn.cwd.to_path_buf(),
        remote_root: local_root,
        file_mode: FILE_MODE_REMOTE_MCP.to_string(),
        token: local_token.clone(),
        before_exec: None,
        after_exec: None,
    })
    .await
    .map_err(Failed)?;
    if let Err(error) = starting().await {
        server.abort();
        return Err(Failed(error));
    }
    tokio::select! {
        biased;
        _ = &mut cancel => {
            server.abort();
            return Err(Cancelled);
        }
        _ = std::future::ready(()) => {}
    }
    *writer_stopped = false;
    let dispatcher = ClientRpcDispatcher::with_mcp(local_addr.port(), local_token, router, mcp);
    let (mut sink, mut stream) = ws.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    tx.send(start.to_string()).expect("new relay writer queue");
    let mut writer = tokio::spawn(async move {
        while let Some(text) = rx.recv().await {
            if sink.send(Message::Text(text.into())).await.is_err() {
                return;
            }
        }
        let _ = sink.send(Message::Close(None)).await;
    });

    let mut terminal_seen = false;
    let mut stop_reason = None;
    let mut waiting_for_user = false;
    let exit_timeout = tokio::time::sleep(Duration::from_secs(600));
    tokio::pin!(exit_timeout);
    let disconnected = |terminal_seen| {
        if terminal_seen {
            DisconnectedAfterResult
        } else {
            Failed(format!("与远端 {label} CLI 借道服务的连接意外中断"))
        }
    };
    let result = loop {
        let msg = tokio::select! {
            biased;
            _ = &mut cancel, if stop_reason.is_none() && !waiting_for_user => {
                if !require_exit_proof {
                    break Err(Cancelled);
                }
                let _ = tx.send(json!({"type":"cancel"}).to_string());
                stop_reason = Some(Cancelled);
                exit_timeout.as_mut().reset(tokio::time::Instant::now() + Duration::from_secs(20));
                continue;
            }
            _ = &mut exit_timeout, if require_exit_proof => {
                break Err(Failed(format!("远端 {label} CLI 未确认退出")));
            }
            msg = stream.next() => msg,
            _ = &mut writer => break Err(disconnected(terminal_seen)),
        };
        let Some(Ok(msg)) = msg else {
            break Err(stop_reason.unwrap_or_else(|| disconnected(terminal_seen)));
        };
        let text = match msg {
            Message::Text(text) => text,
            Message::Close(_) => {
                break Err(stop_reason.unwrap_or_else(|| disconnected(terminal_seen)))
            }
            _ => continue,
        };
        let Ok(frame) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        if !waiting_for_user && dispatcher.handle_frame(&frame, &tx).await {
            continue;
        }
        match frame["type"].as_str() {
            Some("agy_event") if matches!(turn.cli, RelayCli::Agy) => (),
            Some("cli_event") if !matches!(turn.cli, RelayCli::Agy) => (),
            Some("exit") => {
                if let Some(writer_turn) = writer_turn {
                    if (waiting_for_user || frame.get("writerTurn").is_some())
                        && !writer_turn.matches_frame(&frame)
                    {
                        continue;
                    }
                }
                let code = frame["code"]
                    .as_i64()
                    .and_then(|code| i32::try_from(code).ok());
                *writer_stopped =
                    code.is_some() && (!require_exit_proof || frame["writerStopped"] == true);
                if waiting_for_user {
                    break if *writer_stopped {
                        Ok(RelayCompletion::WaitingForUser)
                    } else {
                        Err(Failed(format!("远端 {label} CLI 未确认退出")))
                    };
                }
                if let Some(reason) = stop_reason {
                    break Err(reason);
                }
                break match code {
                    Some(0) if !terminal_seen => {
                        Err(Failed(format!("远端 {label} CLI 未返回回合结果")))
                    }
                    Some(code) => Ok(RelayCompletion::Exited(code)),
                    None => Err(Failed(format!("远端 {label} CLI 退出帧无效"))),
                };
            }
            _ => continue,
        }
        if let Some(line) = frame["line"]
            .as_str()
            .filter(|_| stop_reason.is_none() && !waiting_for_user)
        {
            let is_terminal =
                serde_json::from_str::<Value>(line).is_ok_and(|event| turn.cli.is_terminal(&event));
            if require_exit_proof {
                let wait = if is_terminal || terminal_seen {
                    20
                } else {
                    600
                };
                exit_timeout
                    .as_mut()
                    .reset(tokio::time::Instant::now() + Duration::from_secs(wait));
            }
            terminal_seen |= is_terminal;
            match emit(line.to_owned()).await {
                Ok(ControlFlow::Continue(())) => (),
                Ok(ControlFlow::Break(())) => {
                    let Some(writer_turn) = writer_turn else {
                        break Err(Failed("借道等待缺少已绑定的回合身份".into()));
                    };
                    waiting_for_user = true;
                    let _ = tx.send(
                        json!({"type":"stop","reason":"user_input_required","writerTurn":writer_turn})
                            .to_string(),
                    );
                    dispatcher.abort_all().await;
                }
                Err(error) => {
                    if !require_exit_proof {
                        break Err(Failed(error));
                    }
                    let _ = tx.send(json!({"type":"cancel"}).to_string());
                    stop_reason = Some(Failed(error));
                }
            }
            if waiting_for_user || stop_reason.is_some() {
                exit_timeout
                    .as_mut()
                    .reset(tokio::time::Instant::now() + Duration::from_secs(20));
            }
        }
    };

    server.abort();
    // Pending RPC tasks may hold sender clones. Closing an active relay must
    // drop its WebSocket even if one of those tasks is still blocked.
    drop(stream);
    if !writer.is_finished() {
        writer.abort();
        let _ = writer.await;
    }
    dispatcher.abort_all().await;
    result
}

pub fn is_auth_rejected_http(status: u16, location: Option<&str>) -> bool {
    if status == 401 || status == 403 {
        return true;
    }
    matches!(status, 301 | 302 | 303 | 307 | 308)
        && location.is_some_and(|loc| loc.starts_with("/login") || loc.contains("/login?"))
}

/// 严格校验 URL 仅指向本机环回 `http://(127.0.0.1|localhost|[::1])`。
pub fn is_loopback_http_url(raw: &str) -> bool {
    loopback_endpoint(raw).is_some()
}

/// Client 本地 MultiCC 编排层配置（从本机子进程环境读取，`capability` 永不离开 Client）。
#[derive(Debug, Clone)]
pub struct LocalRouterConfig {
    pub base_url: String,
    pub capability: String,
    pub session_id: String,
    pub turn_id: String,
    pub origin_dispatch_id: String,
    pub image_bridge: String,
}

impl LocalRouterConfig {
    pub fn process_env(&self) -> [(&'static str, &str); 6] {
        [
            ("MULTICC_SESSION_ID", &self.session_id),
            ("MULTICC_BASE_URL", &self.base_url),
            ("MULTICC_TURN_ID", &self.turn_id),
            ("MULTICC_ORIGIN_DISPATCH_ID", &self.origin_dispatch_id),
            ("MULTICC_ROUTER_CAPABILITY", &self.capability),
            ("MULTICC_IMAGE_BRIDGE", &self.image_bridge),
        ]
    }

    pub fn is_valid(&self) -> bool {
        is_loopback_http_url(&self.base_url) && !self.capability.trim().is_empty()
    }

    pub fn from_env() -> Option<Self> {
        let base_url = std::env::var("MULTICC_BASE_URL")
            .ok()
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| is_loopback_http_url(s))?;
        let capability = std::env::var("MULTICC_ROUTER_CAPABILITY")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())?;
        Some(Self {
            base_url,
            capability,
            session_id: std::env::var("MULTICC_SESSION_ID").unwrap_or_default(),
            turn_id: std::env::var("MULTICC_TURN_ID").unwrap_or_default(),
            origin_dispatch_id: std::env::var("MULTICC_ORIGIN_DISPATCH_ID").unwrap_or_default(),
            image_bridge: std::env::var("MULTICC_IMAGE_BRIDGE").unwrap_or_default(),
        })
    }

    /// 构造发往 Host `start` 帧的脱敏元数据：绝不携带 `capability` 或 `baseUrl`。
    pub fn to_start_frame_json(&self) -> Value {
        json!({
            "enabled": true,
            "sessionId": self.session_id,
            "turnId": self.turn_id,
            "originDispatchId": self.origin_dispatch_id,
            "imageBridge": self.image_bridge,
        })
    }
}

/// 统一构造借道 WebSocket URL（将 `http(s)` 转换为 `ws(s)` 并追加子路径，如 `/turn` 或 `/cli-turn`）。
pub fn build_ws_relay_url(relay_base_url: &str, suffix: &str) -> Result<url::Url, String> {
    let mut parsed = url::Url::parse(relay_base_url).map_err(|_| "借道地址格式无效".to_string())?;
    let ws_scheme = match parsed.scheme() {
        "https" => "wss",
        "http" => "ws",
        other => return Err(format!("不支持的借道协议: {other}")),
    };
    parsed
        .set_scheme(ws_scheme)
        .map_err(|_| "无法转换为 WebSocket 协议".to_string())?;
    let base_path = parsed.path().trim_end_matches('/').to_string();
    let clean_suffix = suffix.trim_start_matches('/');
    parsed.set_path(&format!("{base_path}/{clean_suffix}"));
    Ok(parsed)
}

pub async fn dial_relay_ws(
    url: &url::Url,
    token: &str,
    product_label: &str,
) -> Result<WebSocketStream<Box<dyn Io>>, String> {
    let tls = url.scheme() == "wss";
    let host = url
        .host_str()
        .ok_or_else(|| "借道地址缺少主机名".to_string())?
        .to_string();
    let port = url
        .port_or_known_default()
        .unwrap_or(if tls { 443 } else { 80 });

    let tcp = tokio::time::timeout(DIAL_TIMEOUT, TcpStream::connect((host.as_str(), port)))
        .await
        .map_err(|_| format!("连接远端借道服务超时（{host}:{port}）"))?
        .map_err(|err| format!("无法连接到远端借道服务（{host}:{port}）: {err}"))?;
    let _ = tcp.set_nodelay(true);

    let io: Box<dyn Io> = if tls {
        let tls_stream = tokio::time::timeout(DIAL_TIMEOUT, crate::ws_tls::connect(tcp, &host))
            .await
            .map_err(|_| format!("TLS 握手超时（{host}）"))?
            .map_err(|reason| format!("TLS 握手失败（{host}）: {reason}"))?;
        Box::new(tls_stream)
    } else {
        Box::new(tcp)
    };

    let mut req = url
        .as_str()
        .into_client_request()
        .map_err(|err| format!("构造 WebSocket 握手请求失败: {err}"))?;
    let auth_val = HeaderValue::from_str(&format!("Bearer {token}"))
        .map_err(|_| "借道凭据包含非法字符".to_string())?;
    req.headers_mut().insert(AUTHORIZATION, auth_val);

    let cfg = WebSocketConfig::default()
        .max_frame_size(Some(MAX_WS_PAYLOAD))
        .max_message_size(Some(MAX_WS_PAYLOAD));

    match tokio::time::timeout(
        DIAL_TIMEOUT,
        tokio_tungstenite::client_async_with_config(req, io, Some(cfg)),
    )
    .await
    {
        Ok(Ok((ws, _resp))) => Ok(ws),
        Ok(Err(WsError::Http(resp))) => {
            let code = resp.status().as_u16();
            let loc = resp.headers().get("location").and_then(|v| v.to_str().ok());
            if is_auth_rejected_http(code, loc) {
                Err(format!(
                    "{product_label}借道分享码已被撤销或无效，请向出借方重新获取"
                ))
            } else if code == 404 {
                Err(format!(
                    "远端 Host 上对应的{product_label}账号已不存在，或 Host 尚未升级支持{product_label} CLI 借道"
                ))
            } else {
                Err(format!("远端借道服务拒绝握手（HTTP {code}）"))
            }
        }
        Ok(Err(err)) => Err(format!("WebSocket 握手失败: {err}")),
        Err(_) => Err("WebSocket 握手超时".to_string()),
    }
}

/// Client 侧 RPC 分发器：处理来自 Host 的 `host_exec_req`、`router_tool_req`、`router_tool_abort` 与 `mcp_rpc_req`。
pub struct ClientRpcDispatcher {
    local_exec_port: u16,
    local_exec_token: String,
    router_cfg: Option<LocalRouterConfig>,
    mcp_manager: Option<Arc<ClientMcpManager>>,
    http_exec: reqwest::Client,
    http_router: reqwest::Client,
    inflight_router: Arc<Mutex<HashMap<String, AbortHandle>>>,
}

impl ClientRpcDispatcher {
    pub fn new(
        local_exec_port: u16,
        local_exec_token: String,
        router_cfg: Option<LocalRouterConfig>,
    ) -> Self {
        Self::with_mcp(local_exec_port, local_exec_token, router_cfg, None)
    }

    pub fn with_mcp(
        local_exec_port: u16,
        local_exec_token: String,
        router_cfg: Option<LocalRouterConfig>,
        mcp_manager: Option<Arc<ClientMcpManager>>,
    ) -> Self {
        let http_exec = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10 * 60))
            .build()
            .expect("reqwest loopback exec client");
        // router tools 支持长时间 sync dispatch_master（最长 6 小时），仅在断连或 abort 时取消。
        let http_router = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(21_660))
            .build()
            .expect("reqwest loopback router client");
        Self {
            local_exec_port,
            local_exec_token,
            router_cfg,
            mcp_manager,
            http_exec,
            http_router,
            inflight_router: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// 尝试消费一条来自 Host 的 RPC 控制帧；返回 `true` 表示已消费。
    pub async fn handle_frame(&self, val: &Value, ws_tx: &mpsc::UnboundedSender<String>) -> bool {
        match val.get("type").and_then(Value::as_str) {
            Some("host_exec_req") => {
                self.spawn_host_exec(val, ws_tx.clone());
                true
            }
            Some("router_tool_req") => {
                self.spawn_router_tool(val, ws_tx.clone()).await;
                true
            }
            Some("router_tool_abort") => {
                if let Some(req_id) = val.get("reqId").and_then(Value::as_str) {
                    if let Some(handle) = self.inflight_router.lock().await.remove(req_id) {
                        handle.abort();
                    }
                }
                true
            }
            Some("mcp_rpc_req") => {
                self.spawn_mcp_rpc(val, ws_tx.clone());
                true
            }
            _ => false,
        }
    }

    pub async fn abort_all(&self) {
        let handles: Vec<_> = self
            .inflight_router
            .lock()
            .await
            .drain()
            .map(|(_, h)| h)
            .collect();
        for h in handles {
            h.abort();
        }
        if let Some(mcp) = self.mcp_manager.as_ref() {
            mcp.shutdown_all().await;
        }
    }

    fn spawn_mcp_rpc(&self, val: &Value, tx_reply: mpsc::UnboundedSender<String>) {
        let req_id = val
            .get("reqId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let server = val
            .get("server")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let message = val.get("message").cloned().unwrap_or_else(|| json!({}));
        let expect_reply = val
            .get("expectReply")
            .and_then(Value::as_bool)
            .unwrap_or_else(|| message.get("id").is_some_and(|v| !v.is_null()));
        let orig_id = message.get("id").cloned().unwrap_or(Value::Null);
        let mgr = self.mcp_manager.clone();

        tokio::spawn(async move {
            let Some(mgr) = mgr else {
                if expect_reply {
                    let _ = tx_reply.send(
                        json!({
                            "type": "mcp_rpc_res",
                            "reqId": req_id,
                            "response": {
                                "jsonrpc": "2.0",
                                "id": orig_id,
                                "error": { "code": -32601, "message": "Client MCP tunnel not configured" }
                            }
                        })
                        .to_string(),
                    );
                }
                return;
            };
            if let Some(resp) = mgr.handle_rpc(&server, &message, expect_reply).await {
                let _ = tx_reply.send(
                    json!({
                        "type": "mcp_rpc_res",
                        "reqId": req_id,
                        "response": resp,
                    })
                    .to_string(),
                );
            }
        });
    }

    fn spawn_host_exec(&self, val: &Value, tx_reply: mpsc::UnboundedSender<String>) {
        let req_id = val
            .get("reqId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let path = val
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let body = val.get("body").cloned().unwrap_or_else(|| json!({}));
        let http_c = self.http_exec.clone();
        let tok = self.local_exec_token.clone();
        let port = self.local_exec_port;

        tokio::spawn(async move {
            let allowed = matches!(
                path.as_str(),
                "/exec" | "/fs/read" | "/fs/write" | "/fs/edit" | "/fs/list" | "/fs/view_image"
            );
            if !allowed {
                let _ = tx_reply.send(
                    json!({
                        "type": "host_exec_res",
                        "reqId": req_id,
                        "status": 403,
                        "body": { "ok": false, "error": "不允许的远程执行动作" }
                    })
                    .to_string(),
                );
                return;
            }
            let url = format!("http://127.0.0.1:{port}{path}");
            let payload_bytes = serde_json::to_vec(&body).unwrap_or_default();
            let resp = http_c
                .post(&url)
                .header("Authorization", format!("Bearer {tok}"))
                .header("Content-Type", "application/json")
                .body(payload_bytes)
                .send()
                .await;
            let (status, res_body) = match resp {
                Ok(r) => {
                    let code = r.status().as_u16();
                    let bytes = r.bytes().await.unwrap_or_default();
                    let parsed = serde_json::from_slice::<Value>(&bytes).unwrap_or_else(
                        |_| json!({ "ok": false, "error": "invalid local host_exec json" }),
                    );
                    (code, parsed)
                }
                Err(err) => (
                    500,
                    json!({ "ok": false, "error": format!("本机执行桥调用失败: {err}") }),
                ),
            };
            let _ = tx_reply.send(
                json!({
                    "type": "host_exec_res",
                    "reqId": req_id,
                    "status": status,
                    "body": res_body,
                })
                .to_string(),
            );
        });
    }

    async fn spawn_router_tool(&self, val: &Value, tx_reply: mpsc::UnboundedSender<String>) {
        let req_id = val
            .get("reqId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let tool = val
            .get("tool")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let body = val.get("body").cloned().unwrap_or_else(|| json!({}));

        let Some((cfg, endpoint)) = self.router_cfg.as_ref().and_then(|config| {
            loopback_endpoint(&config.base_url).map(|endpoint| (config, endpoint))
        }) else {
            let _ = tx_reply.send(
                json!({
                    "type": "router_tool_res",
                    "reqId": req_id,
                    "status": 503,
                    "contentType": "application/json; charset=utf-8",
                    "bodyText": json!({ "ok": false, "code": "router_unavailable", "error": "本地 MultiCC 编排环境未启用" }).to_string(),
                })
                .to_string(),
            );
            return;
        };
        if !is_valid_router_tool_name(&tool) {
            let _ = tx_reply.send(
                json!({
                    "type": "router_tool_res",
                    "reqId": req_id,
                    "status": 400,
                    "contentType": "application/json; charset=utf-8",
                    "bodyText": json!({ "ok": false, "code": "invalid_tool", "error": "非法的 router 工具名称" }).to_string(),
                })
                .to_string(),
            );
            return;
        }

        let http_c = self.http_router.clone();
        let inflight = self.inflight_router.clone();
        let req_id_key = req_id.clone();
        let capability = cfg.capability.clone();

        let task = tokio::spawn(async move {
            let url = format!("http://{endpoint}{TOOL_PATH}{tool}");
            let payload_bytes = serde_json::to_vec(&body).unwrap_or_default();
            let resp = http_c
                .post(&url)
                .header("content-type", "application/json")
                .header(CAPABILITY_HEADER, capability)
                .body(payload_bytes)
                .send()
                .await;

            match resp {
                Ok(mut r) => {
                    let status = r.status().as_u16();
                    let content_type = r
                        .headers()
                        .get("content-type")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("application/json; charset=utf-8")
                        .to_string();
                    let is_ndjson = content_type
                        .to_ascii_lowercase()
                        .contains("application/x-ndjson");
                    if is_ndjson {
                        let _ = tx_reply.send(
                            json!({
                                "type": "router_tool_stream_start",
                                "reqId": req_id,
                                "status": status,
                                "contentType": content_type,
                            })
                            .to_string(),
                        );
                        while let Ok(Some(chunk)) = r.chunk().await {
                            if chunk.is_empty() {
                                continue;
                            }
                            let text = String::from_utf8_lossy(&chunk).into_owned();
                            if tx_reply
                                .send(
                                    json!({
                                        "type": "router_tool_chunk",
                                        "reqId": req_id,
                                        "chunk": text,
                                    })
                                    .to_string(),
                                )
                                .is_err()
                            {
                                break;
                            }
                        }
                        let _ = tx_reply.send(
                            json!({
                                "type": "router_tool_end",
                                "reqId": req_id,
                            })
                            .to_string(),
                        );
                    } else {
                        let bytes = r.bytes().await.unwrap_or_default();
                        let body_text = String::from_utf8_lossy(&bytes).into_owned();
                        let _ = tx_reply.send(
                            json!({
                                "type": "router_tool_res",
                                "reqId": req_id,
                                "status": status,
                                "contentType": content_type,
                                "bodyText": body_text,
                            })
                            .to_string(),
                        );
                    }
                }
                Err(err) => {
                    let _ = tx_reply.send(
                        json!({
                            "type": "router_tool_res",
                            "reqId": req_id,
                            "status": 502,
                            "contentType": "application/json; charset=utf-8",
                            "bodyText": json!({
                                "ok": false,
                                "code": "router_local_forward_failed",
                                "error": format!("本机编排桥调用失败: {err}")
                            }).to_string(),
                        })
                        .to_string(),
                    );
                }
            }
            inflight.lock().await.remove(&req_id);
        });

        self.inflight_router
            .lock()
            .await
            .insert(req_id_key, task.abort_handle());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_url_validation_rejects_remote_and_https() {
        assert!(is_loopback_http_url("http://127.0.0.1:3000"));
        assert!(is_loopback_http_url("http://localhost:3000"));
        assert!(is_loopback_http_url("http://[::1]:3000"));
        assert!(!is_loopback_http_url("https://127.0.0.1:3000"));
        assert!(!is_loopback_http_url("http://10.0.0.1:3000"));
        assert!(!is_loopback_http_url("http://example.com"));
        assert!(!is_loopback_http_url("not-a-url"));
    }

    #[test]
    fn start_frame_json_redacts_capability_and_base_url() {
        let cfg = LocalRouterConfig {
            base_url: "http://127.0.0.1:3000".into(),
            capability: "super_secret_cap_token".into(),
            session_id: "sess-1".into(),
            turn_id: "turn-2".into(),
            origin_dispatch_id: "op_3".into(),
            image_bridge: "1".into(),
        };
        let payload = cfg.to_start_frame_json();
        let serialized = payload.to_string();
        assert!(!serialized.contains("super_secret_cap_token"));
        assert!(!serialized.contains("127.0.0.1"));
        assert_eq!(payload["enabled"], true);
        assert_eq!(payload["sessionId"], "sess-1");
        assert_eq!(payload["turnId"], "turn-2");
    }
}

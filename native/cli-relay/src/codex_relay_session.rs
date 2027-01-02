//! Codex CLI 级借道（远端大脑 + 本地手脚）的 Host 侧路径解析与会话引擎（无 `App` 依赖）。

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, Response};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::{tungstenite::Message, WebSocketStream};

use multicc_core::agy_remote::FILE_MODE_REMOTE_MCP;
use multicc_core::egress_plugin::LOOPBACK_NO_PROXY;
use multicc_core::http_gate::encode_uri_component;

use crate::cli_relay_bridge::{
    build_cli_remote_guidance, resolve_host_exec_mcp_bin, serve_admitted_ws,
    stable_session_scratch_dir, HostRelayBridge, RouterContext, RouterMcpSpec, START_FRAME_TIMEOUT,
};
use crate::cli_relay_client::RelayWriterTurn;
use crate::decode_uri_component;

const HOST_EXEC_ENV_VARS: &[&str] = &[
    "MULTICC_HOST_EXEC_URL",
    "MULTICC_HOST_EXEC_TOKEN",
    "MULTICC_HOST_EXEC_LOCAL_ROOT",
    "MULTICC_HOST_EXEC_REMOTE_ROOT",
    "MULTICC_HOST_EXEC_OS",
    "MULTICC_HOST_EXEC_FILE_MODE",
];

pub fn host_codex_bin() -> String {
    crate::cli_bin::resolve_codex_bin_string()
}

fn valid_provider_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 256
        && !id.contains('/')
        && !id.contains('\\')
        && !id.chars().any(char::is_control)
}

/// 解析 `/codex-proxy/<providerId>/cli-turn`。
pub fn parse_cli_turn_provider_id(path: &str) -> Option<String> {
    let trimmed = path.trim_end_matches('/');
    let parts: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() == 3
        && parts[0].eq_ignore_ascii_case("codex-proxy")
        && parts[2].eq_ignore_ascii_case("cli-turn")
    {
        let decoded = decode_uri_component(parts[1])?;
        valid_provider_id(&decoded).then_some(decoded)
    } else {
        None
    }
}

/// 解析 `/codex-proxy/<providerId>/cli-ping`。
pub fn parse_cli_ping_provider_id(path: &str) -> Option<String> {
    let trimmed = path.trim_end_matches('/');
    let parts: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() == 3
        && parts[0].eq_ignore_ascii_case("codex-proxy")
        && parts[2].eq_ignore_ascii_case("cli-ping")
    {
        let decoded = decode_uri_component(parts[1])?;
        valid_provider_id(&decoded).then_some(decoded)
    } else {
        None
    }
}

pub fn claims_ws(path: &str) -> bool {
    parse_cli_turn_provider_id(path).is_some()
}

pub fn claims_ping(path: &str) -> bool {
    parse_cli_ping_provider_id(path).is_some()
}

fn isolated_codex_home(provider_id: &str) -> (PathBuf, PathBuf) {
    let digest = Sha256::digest(provider_id.as_bytes());
    let hex: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    let home = std::env::temp_dir()
        .join("multicc-codex-relay-home")
        .join(hex);
    let codex_home = home.join(".codex");
    (home, codex_home)
}

fn ensure_codex_relay_config(
    codex_home: &PathBuf,
    provider_id: &str,
    public_port: u16,
) -> Result<(), String> {
    std::fs::create_dir_all(codex_home)
        .map_err(|err| format!("创建 Host CODEX_HOME 失败: {err}"))?;
    let encoded_provider = encode_uri_component(provider_id);
    let base_url = format!("http://127.0.0.1:{public_port}/codex-proxy/{encoded_provider}");
    let config_toml = format!(
        "model_provider = \"multicc_relay\"\n\n\
[model_providers.multicc_relay]\n\
name = \"MultiCC Relay\"\n\
base_url = \"{base_url}\"\n\
wire_api = \"responses\"\n\
env_key = \"MULTICC_CODEX_RELAY_KEY\"\n"
    );
    let cfg_path = codex_home.join("config.toml");
    let existing = std::fs::read_to_string(&cfg_path).unwrap_or_default();
    if existing != config_toml {
        std::fs::write(&cfg_path, config_toml)
            .map_err(|err| format!("写入 Host CODEX_HOME/config.toml 失败: {err}"))?;
    }
    Ok(())
}

/// host_exec 超时级联的最外层（Codex MCP client）：server 600s
/// < Client 610s < Host 桥 620s < stdio MCP 630s < 本值 640s，
/// 每跳晚 10s 放弃以带回内层结构化响应。级联说明见
/// `multicc_relay_transport::cli_relay_client::HOST_EXEC_CLIENT_TIMEOUT`。
const HOST_EXEC_TOOL_TIMEOUT_SEC: u64 = 640;

fn build_codex_mcp_config_args(
    exec_bin: &str,
    router_mcp: Option<&RouterMcpSpec>,
    bridged_mcp_servers: &[String],
) -> Vec<String> {
    let mut cfg = vec![
        format!("mcp_servers.multicc_host_exec.command={}", json!(exec_bin)),
        format!(
            "mcp_servers.multicc_host_exec.args={}",
            json!(["host-exec-mcp"])
        ),
        format!(
            "mcp_servers.multicc_host_exec.env_vars={}",
            json!(HOST_EXEC_ENV_VARS)
        ),
        "mcp_servers.multicc_host_exec.enabled=true".to_string(),
        "mcp_servers.multicc_host_exec.required=true".to_string(),
        "mcp_servers.multicc_host_exec.startup_timeout_sec=60".to_string(),
        format!(
            "mcp_servers.multicc_host_exec.tool_timeout_sec={}",
            HOST_EXEC_TOOL_TIMEOUT_SEC
        ),
        "mcp_servers.multicc_host_exec.default_tools_approval_mode=\"approve\"".to_string(),
    ];
    if let Some(spec) = router_mcp {
        cfg.extend(spec.codex_config_args());
    }
    for name in bridged_mcp_servers {
        if crate::cli_relay_mcp_tunnel::is_valid_external_mcp_name(name) {
            cfg.extend([
                format!("mcp_servers.{name}.command={}", json!(exec_bin)),
                format!(
                    "mcp_servers.{name}.args={}",
                    json!(["mcp-relay-proxy", "--server", name])
                ),
                format!(
                    "mcp_servers.{name}.env_vars={}",
                    json!(["MULTICC_HOST_EXEC_URL", "MULTICC_HOST_EXEC_TOKEN"])
                ),
                format!("mcp_servers.{name}.enabled=true"),
                format!("mcp_servers.{name}.startup_timeout_sec=60"),
                format!("mcp_servers.{name}.tool_timeout_sec=310"),
                format!("mcp_servers.{name}.default_tools_approval_mode=\"approve\""),
            ]);
        }
    }
    cfg
}

/// Upgrade only after the caller has checked the request's scoped relay grant
/// and resolved the account or provider from the same route.
pub fn handle_admitted_ws(
    request: Request<Body>,
    response_headers: &[(String, String)],
    provider_id: String,
    public_port: u16,
    router_mcp: Option<RouterMcpSpec>,
) -> Response<Body> {
    handle_admitted_ws_with_usage(
        request,
        response_headers,
        provider_id,
        public_port,
        router_mcp,
        None,
    )
}

pub fn handle_admitted_ws_with_usage(
    request: Request<Body>,
    response_headers: &[(String, String)],
    provider_id: String,
    public_port: u16,
    router_mcp: Option<RouterMcpSpec>,
    usage_ctx: Option<multicc_core::relay_usage::RelayUsageContext>,
) -> Response<Body> {
    serve_admitted_ws(request, response_headers, move |socket| {
        serve_codex_relay_session_with_usage(
            socket,
            provider_id,
            public_port,
            router_mcp,
            usage_ctx,
        )
    })
}

#[derive(Debug, Default)]
struct CodexRelayUsageAcc {
    input_tokens: u64,
    cache_read: u64,
    cache_write: u64,
    output_tokens: u64,
    requests: u64,
    latest_total: Option<(u64, u64, u64, u64)>,
}

impl CodexRelayUsageAcc {
    fn feed(&mut self, token_usage: &Value) {
        let read_row = |row: &Value| {
            let get = |k: &str| row.get(k).and_then(Value::as_u64).unwrap_or(0);
            let cached = get("cachedInputTokens");
            let fresh = get("inputTokens").saturating_sub(cached);
            let write = get("cacheWriteInputTokens");
            let output = get("outputTokens");
            (fresh, cached, write, output)
        };
        if let Some(last) = token_usage.get("last").filter(|v| v.is_object()) {
            let (fresh, cached, write, output) = read_row(last);
            self.input_tokens = self.input_tokens.saturating_add(fresh);
            self.cache_read = self.cache_read.saturating_add(cached);
            self.cache_write = self.cache_write.saturating_add(write);
            self.output_tokens = self.output_tokens.saturating_add(output);
            self.requests = self.requests.saturating_add(1);
        } else if let Some(total) = token_usage.get("total").filter(|v| v.is_object()) {
            self.latest_total = Some(read_row(total));
        }
    }

    fn has_any(&self) -> bool {
        self.requests > 0
            || self
                .latest_total
                .is_some_and(|(f, c, w, o)| f > 0 || c > 0 || w > 0 || o > 0)
    }

    fn finish(self) -> multicc_core::relay_usage::RelayUsageDelta {
        use multicc_core::relay_usage::RelayUsageDelta;
        if self.requests > 0 {
            RelayUsageDelta {
                input_tokens: self.input_tokens,
                output_tokens: self.output_tokens,
                cache_write: self.cache_write,
                cache_read: self.cache_read,
                requests: self.requests,
                turns: 1,
                requests_without_usage: 0,
            }
        } else if let Some((fresh, cached, write, output)) = self
            .latest_total
            .filter(|(f, c, w, o)| *f > 0 || *c > 0 || *w > 0 || *o > 0)
        {
            RelayUsageDelta {
                input_tokens: fresh,
                output_tokens: output,
                cache_write: write,
                cache_read: cached,
                requests: 1,
                turns: 1,
                requests_without_usage: 0,
            }
        } else {
            RelayUsageDelta {
                turns: 1,
                requests_without_usage: 1,
                ..Default::default()
            }
        }
    }
}

fn send_codex_error_and_exit(tx: &mpsc::UnboundedSender<String>, message: &str) {
    send_codex_error(tx, message);
    send_codex_exit(
        tx,
        None,
        json!({ "type": "exit", "code": 1, "stderr": message, "writerStopped": true }),
    );
}

fn send_codex_error(tx: &mpsc::UnboundedSender<String>, message: &str) {
    let evt = json!({
        "method": "turn/completed",
        "params": {
            "turn": {
                "status": "failed",
                "error": { "message": message }
            }
        }
    })
    .to_string();
    let _ = tx.send(json!({ "type": "cli_event", "line": evt }).to_string());
}

fn send_codex_exit(
    tx: &mpsc::UnboundedSender<String>,
    writer_turn: Option<&RelayWriterTurn>,
    mut exit: Value,
) {
    if let Some(writer_turn) = writer_turn {
        exit["writerTurn"] = json!(writer_turn);
    }
    let _ = tx.send(exit.to_string());
}

async fn write_jsonrpc(stdin: &mut tokio::process::ChildStdin, val: &Value) -> Result<(), String> {
    let mut line = val.to_string();
    line.push('\n');
    stdin
        .write_all(line.as_bytes())
        .await
        .map_err(|e| format!("写入 codex app-server 失败: {e}"))?;
    let _ = stdin.flush().await;
    Ok(())
}

/// 在已认证的 WebSocket 上运行一次受控 Host `codex app-server` 回合（单元测试可直接调用）。
pub async fn serve_codex_relay_session<S>(
    socket: WebSocketStream<S>,
    provider_id: String,
    public_port: u16,
    router_mcp: Option<RouterMcpSpec>,
) where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    serve_codex_relay_session_with_usage(socket, provider_id, public_port, router_mcp, None).await;
}

pub async fn serve_codex_relay_session_with_usage<S>(
    socket: WebSocketStream<S>,
    provider_id: String,
    public_port: u16,
    router_mcp: Option<RouterMcpSpec>,
    usage_ctx: Option<multicc_core::relay_usage::RelayUsageContext>,
) where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (mut ws_sink, mut ws_stream) = socket.split();
    let (ws_tx, mut ws_rx) = mpsc::unbounded_channel::<String>();

    let writer_task = tokio::spawn(async move {
        while let Some(text) = ws_rx.recv().await {
            if ws_sink.send(Message::Text(text.into())).await.is_err() {
                break;
            }
        }
        let _ = ws_sink.send(Message::Close(None)).await;
    });

    let start_msg = match tokio::time::timeout(START_FRAME_TIMEOUT, async {
        while let Some(Ok(msg)) = ws_stream.next().await {
            if let Message::Text(text) = msg {
                return Some(text.to_string());
            }
        }
        None
    })
    .await
    {
        Ok(Some(text)) => text,
        _ => {
            send_codex_error_and_exit(&ws_tx, "Codex CLI 借道连接未收到有效的启动帧");
            drop(ws_tx);
            let _ = writer_task.await;
            return;
        }
    };

    let start_val: Value = match serde_json::from_str::<Value>(&start_msg) {
        Ok(v) if v.get("type").and_then(Value::as_str) == Some("start") => v,
        _ => {
            send_codex_error_and_exit(&ws_tx, "Codex CLI 借道启动帧格式无效");
            drop(ws_tx);
            let _ = writer_task.await;
            return;
        }
    };

    let writer_turn = RelayWriterTurn::read(&start_val);
    if start_val.get("writerTurn").is_some() && writer_turn.is_none() {
        send_codex_error_and_exit(&ws_tx, "Codex CLI 借道回合标识无效");
        drop(ws_tx);
        let _ = writer_task.await;
        return;
    }
    let clean_opt = |key: &str| {
        start_val
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let model = clean_opt("model");
    let effort = clean_opt("effort").and_then(|level| {
        multicc_core::codex_provider_home::reasoning_level("codex", &level, model.as_deref())
    });
    let thread_id_req = clean_opt("threadId");
    let prompt = start_val
        .get("prompt")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let local_root = start_val
        .get("localRoot")
        .and_then(Value::as_str)
        .unwrap_or(".")
        .to_string();
    let local_os = start_val
        .get("localOs")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string();
    let router_ctx = RouterContext::from_start_frame(&start_val);
    let attachments = crate::cli_relay_attachments::parse_start_attachments(&start_val);
    let skills = crate::cli_relay_skills::parse_start_skills(&start_val);
    let bridged_mcp_servers = crate::cli_relay_mcp_tunnel::parse_start_mcp_servers(&start_val);

    let bridge = match HostRelayBridge::start(ws_tx.clone()).await {
        Ok(b) => b,
        Err(err) => {
            send_codex_error_and_exit(&ws_tx, &err);
            drop(ws_tx);
            let _ = writer_task.await;
            return;
        }
    };

    let exec_bin = match resolve_host_exec_mcp_bin() {
        Ok(b) => b,
        Err(err) => {
            bridge.shutdown().await;
            send_codex_error_and_exit(&ws_tx, &err);
            drop(ws_tx);
            let _ = writer_task.await;
            return;
        }
    };

    let (isolated_home, codex_home) = isolated_codex_home(&provider_id);
    let _ = std::fs::create_dir_all(&isolated_home);
    if let Err(err) = ensure_codex_relay_config(&codex_home, &provider_id, public_port) {
        bridge.shutdown().await;
        send_codex_error_and_exit(&ws_tx, &err);
        drop(ws_tx);
        let _ = writer_task.await;
        return;
    }

    let (scratch_dir, keep_scratch) = stable_session_scratch_dir(
        "codex",
        &provider_id,
        thread_id_req.as_deref(),
        bridge.token(),
    );
    let _ = std::fs::create_dir_all(&scratch_dir);

    let active_router_mcp = router_ctx.as_ref().and(router_mcp.as_ref());
    let mcp_cfg_args =
        build_codex_mcp_config_args(&exec_bin, active_router_mcp, &bridged_mcp_servers);

    let codex_bin = host_codex_bin();
    let mut cmd = Command::new(&codex_bin);
    cmd.args(["app-server", "--listen", "stdio://"]);
    for cfg in &mcp_cfg_args {
        cmd.args(["-c", cfg]);
    }
    cmd.current_dir(&scratch_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env("HOME", &isolated_home)
        .env("USERPROFILE", &isolated_home)
        .env("CODEX_HOME", &codex_home)
        .env("MULTICC_CODEX_RELAY_KEY", "multicc-cli-relay")
        .env("NO_PROXY", LOOPBACK_NO_PROXY)
        .env("no_proxy", LOOPBACK_NO_PROXY)
        .env_remove("OPENAI_API_KEY")
        .env_remove("MULTICC_CODEX_CLI_RELAY_JSON");
    bridge.apply_child_env(
        &mut cmd,
        &local_root,
        &scratch_dir.to_string_lossy(),
        &local_os,
        FILE_MODE_REMOTE_MCP,
        router_ctx.as_ref(),
    );

    #[cfg(unix)]
    cmd.process_group(0);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) => {
            bridge.shutdown().await;
            if !keep_scratch {
                let _ = std::fs::remove_dir_all(&scratch_dir);
            }
            send_codex_error_and_exit(
                &ws_tx,
                &format!("Host 启动 Codex app-server 失败（{codex_bin}）: {err}"),
            );
            drop(ws_tx);
            let _ = writer_task.await;
            return;
        }
    };

    let mut child_stdin = child.stdin.take().expect("codex stdin");
    let child_stdout = child.stdout.take().expect("codex stdout");
    let child_stderr = child.stderr.take();

    enum ClientStop {
        CancelOrDisconnect,
        WaitingForUser,
    }
    let (stop_tx, mut stop_rx) = oneshot::channel::<ClientStop>();
    let bridge_handle = bridge.handle();
    let expected_writer = writer_turn.clone();
    let reader_task = tokio::spawn(async move {
        let mut stop = ClientStop::CancelOrDisconnect;
        while let Some(msg_res) = ws_stream.next().await {
            let Ok(msg) = msg_res else { break };
            match msg {
                Message::Text(text) => {
                    if let Ok(val) = serde_json::from_str::<Value>(&text) {
                        if val["type"] == "cancel" {
                            break;
                        }
                        if val["type"] == "stop" && val["reason"] == "user_input_required" {
                            if expected_writer
                                .as_ref()
                                .is_some_and(|turn| turn.matches_frame(&val))
                            {
                                stop = ClientStop::WaitingForUser;
                                break;
                            }
                            continue;
                        }
                        bridge_handle.handle_client_frame(&val).await;
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
        bridge_handle.fail_all_pending().await;
        let _ = stop_tx.send(stop);
    });

    let stderr_task = tokio::spawn(async move {
        let mut collected = String::new();
        if let Some(err) = child_stderr {
            let mut lines = BufReader::new(err).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if collected.len() < 4096 {
                    if !collected.is_empty() {
                        collected.push('\n');
                    }
                    collected.push_str(&line);
                }
            }
        }
        collected
    });

    let staged_attachments = if attachments.is_empty() {
        None
    } else {
        match crate::cli_relay_attachments::stage_attachments_to_dir(
            &scratch_dir,
            bridge.token(),
            &attachments,
        ) {
            Ok(staged) => Some(staged),
            Err(err) => {
                drop(child_stdin);
                let writer_stopped = stop_relay_child(&mut child, false).await;
                reader_task.abort();
                stderr_task.abort();
                bridge.shutdown().await;
                if writer_stopped {
                    send_codex_error(&ws_tx, &err);
                }
                send_codex_exit(
                    &ws_tx,
                    writer_turn.as_ref(),
                    json!({
                        "type":"exit","code":1,"writerStopped":writer_stopped
                    }),
                );
                drop(ws_tx);
                let _ = writer_task.await;
                return;
            }
        }
    };
    let effective_prompt = match staged_attachments.as_ref() {
        Some(staged) => {
            crate::cli_relay_attachments::rewrite_prompt_with_staged_paths(&prompt, staged)
        }
        None => prompt,
    };

    let mut guidance = build_cli_remote_guidance(
        "Codex",
        &local_root,
        &scratch_dir.to_string_lossy(),
        &local_os,
        active_router_mcp.is_some(),
    );
    let skills_block = crate::cli_relay_skills::format_skills_guidance(&skills);
    if !skills_block.is_empty() {
        guidance.push_str("\n\n");
        guidance.push_str(&skills_block);
    }
    let wrapped_prompt = format!("{guidance}\n\n{effective_prompt}");
    let scratch_str = scratch_dir.to_string_lossy().into_owned();

    // 驱动 codex app-server 单回合协议：
    // 1. initialize -> initialized
    // 2. thread/resume (若失败回退 thread/start)，强制 approvalPolicy="untrusted", sandbox="read-only"
    // 3. turn/start
    // 4. 拦截并硬拒绝一切 built-in requestApproval，透传全部事件通知直至 turn/completed
    let mut lines = BufReader::new(child_stdout).lines();
    let mut next_rpc_id: u64 = 1;
    let mut rpc_failed: Option<String> = None;
    let mut client_cancelled = false;
    let mut waiting_for_user = false;

    let init_id = next_rpc_id;
    next_rpc_id += 1;
    if let Err(err) = write_jsonrpc(
        &mut child_stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": init_id,
            "method": "initialize",
            "params": {
                "clientInfo": {
                    "name": "multicc-codex-relay",
                    "title": "MultiCC Codex Relay",
                    "version": "0.1.0"
                }
            }
        }),
    )
    .await
    {
        rpc_failed = Some(err);
    }

    #[derive(PartialEq, Eq)]
    enum Phase {
        WaitInit(u64),
        WaitThread { req_id: u64, tried_resume: bool },
        WaitTurnStart(u64),
        Streaming { thread_id: String },
        Done,
    }

    let mut phase = Phase::WaitInit(init_id);
    let mut active_thread_id: Option<String> = None;
    let mut usage_acc = CodexRelayUsageAcc::default();
    let mut observed_model = model.clone();

    while rpc_failed.is_none() && phase != Phase::Done {
        let next_line = tokio::select! {
            line = lines.next_line() => line,
            stop = &mut stop_rx => {
                waiting_for_user = matches!(stop, Ok(ClientStop::WaitingForUser));
                client_cancelled = !waiting_for_user;
                break;
            }
        };
        let Ok(Some(line)) = next_line else {
            rpc_failed = Some("Host Codex app-server 提前退出".to_string());
            break;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };

        // 1) Server-initiated JSON-RPC request（id + method）：对所有本地执行/改盘审批一律硬拒绝！
        if msg.get("id").is_some_and(|v| !v.is_null())
            && msg.get("method").and_then(Value::as_str).is_some()
        {
            let req_id = msg.get("id").cloned().unwrap_or(Value::Null);
            let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
            if method == "item/tool/requestUserInput"
                && active_thread_id.as_deref().is_some_and(|id| {
                    msg["params"]["threadId"]
                        .as_str()
                        .is_none_or(|source| source == id)
                })
                && ws_tx
                    .send(json!({"type": "cli_event", "line": trimmed}).to_string())
                    .is_err()
            {
                client_cancelled = true;
                break;
            }
            let reply = if method.contains("requestApproval") || method.ends_with("Approval") {
                json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": { "decision": "decline" }
                })
            } else {
                json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "error": {
                        "code": -32601,
                        "message": "Remote Codex relay declines host interactive requests; use multicc_host_exec MCP tools"
                    }
                })
            };
            if let Err(err) = write_jsonrpc(&mut child_stdin, &reply).await {
                rpc_failed = Some(err);
                break;
            }
            continue;
        }

        // 2) JSON-RPC response to our own initialize / thread/* / turn/start request
        if let Some(resp_id) = msg.get("id").and_then(Value::as_u64) {
            let is_err = msg.get("error").is_some_and(|v| !v.is_null());
            let err_msg = msg
                .pointer("/error/message")
                .and_then(Value::as_str)
                .unwrap_or("codex app-server RPC error")
                .to_string();
            match &phase {
                Phase::WaitInit(expected) if *expected == resp_id => {
                    if is_err {
                        rpc_failed = Some(format!("Codex initialize 失败: {err_msg}"));
                        break;
                    }
                    let _ = write_jsonrpc(
                        &mut child_stdin,
                        &json!({ "jsonrpc": "2.0", "method": "initialized", "params": {} }),
                    )
                    .await;
                    let req_id = next_rpc_id;
                    next_rpc_id += 1;
                    let (method, mut params, tried_resume) = if let Some(tid) = &thread_id_req {
                        (
                            "thread/resume",
                            json!({
                                "threadId": tid,
                                "excludeTurns": true,
                                "cwd": scratch_str,
                                "approvalPolicy": "untrusted",
                                "sandbox": "read-only",
                            }),
                            true,
                        )
                    } else {
                        (
                            "thread/start",
                            json!({
                                "cwd": scratch_str,
                                "approvalPolicy": "untrusted",
                                "sandbox": "read-only",
                                "threadSource": "multicc-codex-relay",
                                "sessionStartSource": "startup",
                            }),
                            false,
                        )
                    };
                    if let Some(m) = &model {
                        if let Some(map) = params.as_object_mut() {
                            map.insert("model".to_string(), json!(m));
                        }
                    }
                    if let Err(err) = write_jsonrpc(
                        &mut child_stdin,
                        &json!({ "jsonrpc": "2.0", "id": req_id, "method": method, "params": params }),
                    )
                    .await
                    {
                        rpc_failed = Some(err);
                        break;
                    }
                    phase = Phase::WaitThread {
                        req_id,
                        tried_resume,
                    };
                }
                Phase::WaitThread {
                    req_id: expected,
                    tried_resume,
                } if *expected == resp_id => {
                    if is_err && *tried_resume {
                        // thread/resume 失败则自动降级新建 thread
                        let new_req_id = next_rpc_id;
                        next_rpc_id += 1;
                        let mut params = json!({
                            "cwd": scratch_str,
                            "approvalPolicy": "untrusted",
                            "sandbox": "read-only",
                            "threadSource": "multicc-codex-relay",
                            "sessionStartSource": "startup",
                        });
                        if let Some(m) = &model {
                            if let Some(map) = params.as_object_mut() {
                                map.insert("model".to_string(), json!(m));
                            }
                        }
                        if let Err(err) = write_jsonrpc(
                            &mut child_stdin,
                            &json!({ "jsonrpc": "2.0", "id": new_req_id, "method": "thread/start", "params": params }),
                        )
                        .await
                        {
                            rpc_failed = Some(err);
                            break;
                        }
                        phase = Phase::WaitThread {
                            req_id: new_req_id,
                            tried_resume: false,
                        };
                    } else if is_err {
                        rpc_failed = Some(format!("Codex thread/start 失败: {err_msg}"));
                        break;
                    } else {
                        let tid = msg
                            .pointer("/result/thread/id")
                            .or_else(|| msg.pointer("/result/threadId"))
                            .or_else(|| msg.pointer("/result/id"))
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                            .or_else(|| thread_id_req.clone())
                            .unwrap_or_default();
                        if tid.is_empty() {
                            rpc_failed = Some("Codex 未返回有效 threadId".to_string());
                            break;
                        }
                        active_thread_id = Some(tid.clone());
                        // 若是 resume，显式补发 thread/started 便于客户端记录 threadId
                        let _ = ws_tx.send(
                            json!({
                                "type": "cli_event",
                                "line": json!({
                                    "method": "thread/started",
                                    "params": { "thread": { "id": tid } }
                                }).to_string()
                            })
                            .to_string(),
                        );
                        let turn_req_id = next_rpc_id;
                        next_rpc_id += 1;
                        let mut turn_input =
                            vec![json!({ "type": "text", "text": wrapped_prompt })];
                        if let Some(staged) = staged_attachments.as_ref() {
                            for (_, host_path) in staged.entries() {
                                turn_input.push(json!({
                                    "type": "localImage",
                                    "path": host_path.to_string_lossy(),
                                }));
                            }
                        }
                        let mut turn_params = json!({
                            "threadId": tid,
                            "input": turn_input,
                        });
                        if let Some(e) = &effort {
                            if let Some(map) = turn_params.as_object_mut() {
                                map.insert("effort".to_string(), json!(e));
                            }
                        }
                        if let Err(err) = write_jsonrpc(
                            &mut child_stdin,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": turn_req_id,
                                "method": "turn/start",
                                "params": turn_params
                            }),
                        )
                        .await
                        {
                            rpc_failed = Some(err);
                            break;
                        }
                        phase = Phase::WaitTurnStart(turn_req_id);
                    }
                }
                Phase::WaitTurnStart(expected) if *expected == resp_id => {
                    if is_err {
                        rpc_failed = Some(format!("Codex turn/start 失败: {err_msg}"));
                        break;
                    }
                    phase = Phase::Streaming {
                        thread_id: active_thread_id.clone().unwrap_or_default(),
                    };
                }
                _ => {}
            }
            continue;
        }

        // 3) Notification from codex app-server → 透传给 Client
        if let Some(method) = msg.get("method").and_then(Value::as_str) {
            if method == "thread/tokenUsage/updated" {
                if let Some(tu) = msg.pointer("/params/tokenUsage") {
                    usage_acc.feed(tu);
                }
            } else if observed_model.is_none()
                && (method == "thread/started" || method == "turn/started")
            {
                observed_model = msg
                    .pointer("/params/model")
                    .or_else(|| msg.pointer("/params/thread/model"))
                    .or_else(|| msg.pointer("/params/turn/model"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
            }
            if ws_tx
                .send(json!({ "type": "cli_event", "line": trimmed }).to_string())
                .is_err()
            {
                client_cancelled = true;
                break;
            }
            if method == "turn/completed" {
                let evt_tid = msg
                    .pointer("/params/threadId")
                    .or_else(|| msg.pointer("/params/thread/id"))
                    .and_then(Value::as_str);
                let is_main = match (&phase, evt_tid) {
                    (Phase::Streaming { thread_id }, Some(et)) if !thread_id.is_empty() => {
                        et == thread_id
                    }
                    _ => true,
                };
                if is_main {
                    phase = Phase::Done;
                }
            }
        }
    }

    drop(child_stdin);
    let writer_stopped = stop_relay_child(&mut child, waiting_for_user).await;
    let mut stderr_task = stderr_task;
    let stderr_text = tokio::time::timeout(Duration::from_secs(2), &mut stderr_task)
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default();
    stderr_task.abort();
    reader_task.abort();
    let _ = reader_task.await;
    bridge.shutdown().await;
    if !keep_scratch {
        let _ = std::fs::remove_dir_all(&scratch_dir);
    }

    if let Some(ctx) = usage_ctx {
        if usage_acc.has_any() || matches!(phase, Phase::Done) || waiting_for_user {
            let delta = usage_acc.finish();
            let model_name = observed_model.unwrap_or_else(|| "unknown".to_owned());
            let day = multicc_core::relay_usage::local_day_today();
            tokio::task::spawn_blocking(move || {
                if let Err(err) = multicc_core::relay_usage::record(
                    &ctx.data_root,
                    &day,
                    &ctx.share,
                    &model_name,
                    delta,
                ) {
                    eprintln!("[multicc-relay] codex relay usage write failed: {err}");
                }
            });
        }
    }

    let mut exit = json!({"type":"exit","writerStopped":writer_stopped});
    let exit_code = if waiting_for_user {
        exit["reason"] = json!("user_input_required");
        if writer_stopped {
            0
        } else {
            1
        }
    } else if !writer_stopped || client_cancelled {
        if client_cancelled {
            130
        } else {
            1
        }
    } else if let Some(err) = rpc_failed {
        let full = if stderr_text.trim().is_empty() {
            err
        } else {
            format!("{err}（{}）", stderr_text.trim())
        };
        send_codex_error(&ws_tx, &full);
        exit["stderr"] = json!(full);
        1
    } else {
        exit["stderr"] = json!(stderr_text);
        0
    };
    exit["code"] = json!(exit_code);
    send_codex_exit(&ws_tx, writer_turn.as_ref(), exit);

    drop(ws_tx);
    let _ = writer_task.await;
}

async fn stop_relay_child(child: &mut tokio::process::Child, graceful: bool) -> bool {
    let pid = child.id().unwrap_or_default();
    if graceful
        && tokio::time::timeout(Duration::from_secs(2), child.wait())
            .await
            .is_ok_and(|status| status.is_ok())
    {
        return multicc_core::writer_group::stop_owned(pid).await;
    }
    let _ = child.start_kill();
    let stopped = tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .is_ok_and(|status| status.is_ok());
    stopped && multicc_core::writer_group::stop_owned(pid).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_codex_cli_relay_paths() {
        assert_eq!(
            parse_cli_turn_provider_id("/codex-proxy/codex-official/cli-turn"),
            Some("codex-official".to_string())
        );
        assert_eq!(
            parse_cli_ping_provider_id("/codex-proxy/p_123/cli-ping/"),
            Some("p_123".to_string())
        );
        assert_eq!(parse_cli_turn_provider_id("/codex-proxy/p/responses"), None);
    }

    #[test]
    fn codex_mcp_config_uses_env_vars_and_never_embeds_secrets() {
        let router = RouterMcpSpec {
            command: "/usr/local/bin/multicc-gateway".to_string(),
            args: vec!["router-mcp".to_string()],
        };
        let args = build_codex_mcp_config_args(
            "/usr/local/bin/multicc-gateway",
            Some(&router),
            &["playwright".to_string()],
        );
        let joined = args.join("\n");
        assert!(joined.contains("mcp_servers.multicc_host_exec.env_vars="));
        assert!(joined.contains("mcp_servers.multicc_host_exec.tool_timeout_sec=640"));
        assert!(joined.contains("mcp_servers.multicc_router.env_vars="));
        assert!(joined.contains("mcp_servers.multicc_router.args=[\"router-mcp\"]"));
        assert!(joined.contains("\"MULTICC_ROUTER_CAPABILITY\""));
        assert!(!joined.contains("MULTICC_RUST_ADDON"));
        assert!(joined.contains(
            "mcp_servers.playwright.args=[\"mcp-relay-proxy\",\"--server\",\"playwright\"]"
        ));
        assert!(joined.contains("default_tools_approval_mode=\"approve\""));
        assert!(!joined.contains("Bearer "));
    }
}

#[cfg(test)]
mod usage_tests {
    use super::*;

    #[test]
    fn codex_acc_sums_last_and_falls_back_to_latest_total() {
        let mut acc = CodexRelayUsageAcc::default();
        acc.feed(
            &json!({"last": {"inputTokens": 1000, "cachedInputTokens": 800, "outputTokens": 50}}),
        );
        acc.feed(&json!({"last": {"inputTokens": 1200, "cachedInputTokens": 900, "cacheWriteInputTokens": 10, "outputTokens": 70}}));
        let d = acc.finish();
        assert_eq!(d.input_tokens, 500);
        assert_eq!(d.cache_read, 1700);
        assert_eq!(d.cache_write, 10);
        assert_eq!(d.output_tokens, 120);
        assert_eq!(d.requests, 2);
        assert_eq!(d.turns, 1);

        let mut total_only = CodexRelayUsageAcc::default();
        total_only.feed(
            &json!({"total": {"inputTokens": 400, "cachedInputTokens": 100, "outputTokens": 20}}),
        );
        total_only.feed(
            &json!({"total": {"inputTokens": 900, "cachedInputTokens": 300, "outputTokens": 60}}),
        );
        let d2 = total_only.finish();
        assert_eq!(d2.input_tokens, 600);
        assert_eq!(d2.cache_read, 300);
        assert_eq!(d2.output_tokens, 60);
        assert_eq!(d2.requests, 1);
        assert_eq!(d2.turns, 1);
    }
}

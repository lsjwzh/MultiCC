//! Claude Code CLI 级借道（远端大脑 + 本地手脚）的 Host 侧路径解析与会话引擎（无 `App` 依赖）。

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

use crate::cli_relay_attachments::{build_claude_stream_json_user_line, parse_start_attachments};
use crate::cli_relay_bridge::{
    build_cli_remote_guidance, build_inline_mcp_servers_json_with_external, serve_admitted_ws,
    stable_session_scratch_dir, HostRelayBridge, RouterContext, RouterMcpSpec, START_FRAME_TIMEOUT,
};
use crate::cli_relay_mcp_tunnel::parse_start_mcp_servers;
use crate::cli_relay_skills::{format_skills_guidance, parse_start_skills};
use crate::decode_uri_component;

/// 远程 CLI 模式下允许的 Claude 内置工具（联网检索 + 进程内子代理/任务跟踪，绝不触碰 Host 磁盘或 Shell）。
pub const CLAUDE_RELAY_BUILTIN_TOOLS: &str =
    "WebSearch,WebFetch,Agent,TodoWrite,TaskCreate,TaskUpdate,TaskList,TaskGet";

const CLAUDE_ALT_TRANSPORT_KEYS: &[&str] = &[
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
    "ANTHROPIC_BEDROCK_BASE_URL",
    "ANTHROPIC_VERTEX_BASE_URL",
];

pub fn host_claude_bin() -> String {
    crate::cli_bin::resolve_claude_bin_string()
}

fn valid_provider_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 256
        && !id.contains('/')
        && !id.contains('\\')
        && !id.chars().any(char::is_control)
}

/// 解析 `/claude-proxy/<providerId>/remote/cli-turn`。
pub fn parse_cli_turn_provider_id(path: &str) -> Option<String> {
    let trimmed = path.trim_end_matches('/');
    let parts: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() == 4
        && parts[0].eq_ignore_ascii_case("claude-proxy")
        && parts[2].eq_ignore_ascii_case("remote")
        && parts[3].eq_ignore_ascii_case("cli-turn")
    {
        let decoded = decode_uri_component(parts[1])?;
        valid_provider_id(&decoded).then_some(decoded)
    } else {
        None
    }
}

/// 解析 `/claude-proxy/<providerId>/remote/cli-ping`。
pub fn parse_cli_ping_provider_id(path: &str) -> Option<String> {
    let trimmed = path.trim_end_matches('/');
    let parts: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() == 4
        && parts[0].eq_ignore_ascii_case("claude-proxy")
        && parts[2].eq_ignore_ascii_case("remote")
        && parts[3].eq_ignore_ascii_case("cli-ping")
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

fn isolated_claude_config_dir(provider_id: &str) -> PathBuf {
    let digest = Sha256::digest(provider_id.as_bytes());
    let hex: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    std::env::temp_dir()
        .join("multicc-claude-relay-config")
        .join(hex)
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
        serve_claude_relay_session_with_usage(
            socket,
            provider_id,
            public_port,
            router_mcp,
            usage_ctx,
        )
    })
}

fn send_claude_exit(
    tx: &mpsc::UnboundedSender<String>,
    writer_turn: Option<&crate::cli_relay_client::RelayWriterTurn>,
    mut exit: Value,
) {
    if let Some(writer_turn) = writer_turn {
        exit["writerTurn"] = json!(writer_turn);
    }
    let _ = tx.send(exit.to_string());
}

fn send_claude_error_and_exit(tx: &mpsc::UnboundedSender<String>, message: &str) {
    send_claude_error_and_exit_for_turn(tx, None, message);
}

fn send_claude_error_and_exit_for_turn(
    tx: &mpsc::UnboundedSender<String>,
    writer_turn: Option<&crate::cli_relay_client::RelayWriterTurn>,
    message: &str,
) {
    let evt = json!({
        "type": "result",
        "subtype": "error_during_execution",
        "is_error": true,
        "result": message,
        "session_id": "",
    })
    .to_string();
    let _ = tx.send(json!({ "type": "cli_event", "line": evt }).to_string());
    send_claude_exit(
        tx,
        writer_turn,
        json!({ "type": "exit", "code": 1, "stderr": message, "writerStopped": true }),
    );
}

/// 在已认证的 WebSocket 上执行一轮受控 Host `claude -p` 回合（单元测试可直接调用）。
pub async fn serve_claude_relay_session<S>(
    socket: WebSocketStream<S>,
    provider_id: String,
    public_port: u16,
    router_mcp: Option<RouterMcpSpec>,
) where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    serve_claude_relay_session_with_usage(socket, provider_id, public_port, router_mcp, None).await;
}

pub async fn serve_claude_relay_session_with_usage<S>(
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
            send_claude_error_and_exit(&ws_tx, "Claude CLI 借道连接未收到有效的启动帧");
            drop(ws_tx);
            let _ = writer_task.await;
            return;
        }
    };

    let start_val: Value = match serde_json::from_str::<Value>(&start_msg) {
        Ok(v) if v.get("type").and_then(Value::as_str) == Some("start") => v,
        _ => {
            send_claude_error_and_exit(&ws_tx, "Claude CLI 借道启动帧格式无效");
            drop(ws_tx);
            let _ = writer_task.await;
            return;
        }
    };
    let writer_turn = crate::cli_relay_client::RelayWriterTurn::read(&start_val);
    if start_val.get("writerTurn").is_some() && writer_turn.is_none() {
        send_claude_error_and_exit(&ws_tx, "Claude CLI 借道回合标识格式无效");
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
    // Older clients sent a combined workflow/strength choice. This relay exposes
    // Agent but its tool allowlist does not expose Workflow.
    let effort = clean_opt("effort")
        .and_then(|s| {
            if s == "ultracode" {
                multicc_core::cli_capability::legacy_claude_effort(model.as_deref().unwrap_or(""))
                    .map(str::to_owned)
            } else {
                Some(s)
            }
        })
        .filter(|s| {
            multicc_core::cli_capability::supports_effort(
                "claude",
                model.as_deref().unwrap_or(""),
                s,
            )
        });
    let session_id = clean_opt("sessionId");
    let resume = start_val
        .get("resume")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let system_prompt_append = start_val
        .get("systemPromptAppend")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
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
    let attachments = parse_start_attachments(&start_val);
    let has_attachments = !attachments.is_empty();
    let skills = parse_start_skills(&start_val);
    let bridged_mcp_servers = parse_start_mcp_servers(&start_val);

    let bridge = match HostRelayBridge::start(ws_tx.clone()).await {
        Ok(b) => b,
        Err(err) => {
            send_claude_error_and_exit(&ws_tx, &err);
            drop(ws_tx);
            let _ = writer_task.await;
            return;
        }
    };

    let active_router_mcp = router_ctx.as_ref().and(router_mcp.as_ref());
    let mcp_config_json = match build_inline_mcp_servers_json_with_external(
        active_router_mcp,
        &bridged_mcp_servers,
    ) {
        Ok(v) => v.to_string(),
        Err(err) => {
            bridge.shutdown().await;
            send_claude_error_and_exit(&ws_tx, &err);
            drop(ws_tx);
            let _ = writer_task.await;
            return;
        }
    };

    // 按 (provider_id, session_id) 分配确定性空目录，确保 Claude `--resume` 跨轮 cwd 哈希一致。
    let (scratch_dir, keep_scratch) = stable_session_scratch_dir(
        "claude",
        &provider_id,
        session_id.as_deref(),
        bridge.token(),
    );
    let _ = std::fs::create_dir_all(&scratch_dir);
    let claude_config_dir = isolated_claude_config_dir(&provider_id);
    let _ = std::fs::create_dir_all(&claude_config_dir);

    let mut guidance = format!(
        "{}\n- Built-in `WebSearch`, `WebFetch`, `Agent` (subagents), and `TodoWrite` remain enabled; subagents inherit `multicc_host_exec`.",
        build_cli_remote_guidance(
            "Claude Code",
            &local_root,
            &scratch_dir.to_string_lossy(),
            &local_os,
            active_router_mcp.is_some(),
        )
    );
    let skills_block = format_skills_guidance(&skills);
    if !skills_block.is_empty() {
        guidance.push_str("\n\n");
        guidance.push_str(&skills_block);
    }
    let full_append = if system_prompt_append.trim().is_empty() {
        guidance
    } else {
        format!("{guidance}\n\n{system_prompt_append}")
    };

    let mut args: Vec<String> = vec![
        "-p".to_string(),
        "--output-format".to_string(),
        "stream-json".to_string(),
        "--verbose".to_string(),
        "--include-partial-messages".to_string(),
        "--tools".to_string(),
        CLAUDE_RELAY_BUILTIN_TOOLS.to_string(),
        "--strict-mcp-config".to_string(),
        "--mcp-config".to_string(),
        mcp_config_json,
        "--setting-sources".to_string(),
        String::new(),
        "--dangerously-skip-permissions".to_string(),
        "--append-system-prompt".to_string(),
        full_append,
    ];
    if has_attachments {
        args.push("--input-format".to_string());
        args.push("stream-json".to_string());
    }
    if let Some(m) = model.as_deref() {
        args.push("--model".to_string());
        args.push(m.to_string());
    }
    if let Some(e) = effort.as_deref() {
        args.push("--effort".to_string());
        args.push(e.to_string());
    }
    if let Some(sid) = session_id.as_deref() {
        if resume {
            args.push("--resume".to_string());
        } else {
            args.push("--session-id".to_string());
        }
        args.push(sid.to_string());
    }
    let stream_json_input = if has_attachments {
        Some(build_claude_stream_json_user_line(&prompt, &attachments))
    } else {
        args.push(prompt);
        None
    };

    let encoded_provider = encode_uri_component(&provider_id);
    let proxy_base_url =
        format!("http://127.0.0.1:{public_port}/claude-proxy/{encoded_provider}/cli-relay");

    let claude_bin = host_claude_bin();
    let mut cmd = Command::new(&claude_bin);
    cmd.args(&args)
        .current_dir(&scratch_dir)
        .stdin(if stream_json_input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env("CLAUDE_CONFIG_DIR", &claude_config_dir)
        .env("ANTHROPIC_BASE_URL", &proxy_base_url)
        .env("ANTHROPIC_API_KEY", "multicc-cli-relay")
        .env("ANTHROPIC_AUTH_TOKEN", "")
        .env("CLAUDE_CODE_OAUTH_TOKEN", "")
        .env("CLAUDE_CODE_ENABLE_TODO_TOOLS", "1")
        .env("NO_PROXY", LOOPBACK_NO_PROXY)
        .env("no_proxy", LOOPBACK_NO_PROXY)
        .env_remove("MULTICC_CLAUDE_CLI_RELAY_JSON");
    for key in CLAUDE_ALT_TRANSPORT_KEYS {
        cmd.env(key, "");
    }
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
    #[cfg(unix)]
    cmd.process_group(0);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) => {
            bridge.shutdown().await;
            if !keep_scratch {
                let _ = std::fs::remove_dir_all(&scratch_dir);
            }
            send_claude_error_and_exit(
                &ws_tx,
                &format!("Host 启动 Claude CLI 失败（{claude_bin}）: {err}"),
            );
            drop(ws_tx);
            let _ = writer_task.await;
            return;
        }
    };

    if let Some(input_line) = stream_json_input {
        if let Some(mut stdin) = child.stdin.take() {
            tokio::spawn(async move {
                let _ = stdin.write_all(input_line.as_bytes()).await;
                let _ = stdin.write_all(b"\n").await;
                let _ = stdin.flush().await;
                let _ = stdin.shutdown().await;
            });
        }
    }

    let child_stdout = child.stdout.take();
    let child_stderr = child.stderr.take();

    let (cancel_tx, mut cancel_rx) = oneshot::channel::<()>();
    let bridge_handle = bridge.handle();
    let reader_task = tokio::spawn(async move {
        while let Some(msg_res) = ws_stream.next().await {
            let Ok(msg) = msg_res else { break };
            match msg {
                Message::Text(text) => {
                    if let Ok(val) = serde_json::from_str::<Value>(&text) {
                        if val["type"] == "cancel" {
                            break;
                        }
                        bridge_handle.handle_client_frame(&val).await;
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
        bridge_handle.fail_all_pending().await;
        let _ = cancel_tx.send(());
    });

    let ws_tx_out = ws_tx.clone();
    let initial_model = model.clone();
    let stdout_task = tokio::spawn(async move {
        let mut saw_result = false;
        let mut result_event: Option<Value> = None;
        let mut observed_model = initial_model;
        if let Some(out) = child_stdout {
            let mut lines = BufReader::new(out).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if observed_model.is_none()
                    && (line.contains("\"type\":\"system\"")
                        || line.contains("\"type\": \"system\""))
                {
                    if let Ok(val) = serde_json::from_str::<Value>(&line) {
                        if val.get("type").and_then(Value::as_str) == Some("system") {
                            observed_model = val
                                .get("model")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_owned);
                        }
                    }
                }
                if line.contains("\"type\":\"result\"") || line.contains("\"type\": \"result\"") {
                    if let Ok(val) = serde_json::from_str::<Value>(&line) {
                        if val.get("type").and_then(Value::as_str) == Some("result") {
                            saw_result = true;
                            result_event = Some(val);
                        }
                    }
                }
                if ws_tx_out
                    .send(json!({ "type": "cli_event", "line": line }).to_string())
                    .is_err()
                {
                    break;
                }
            }
        }
        (saw_result, result_event, observed_model)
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

    let pid = child.id().unwrap_or_default();
    let (exit_code, client_cancelled, reaped) = tokio::select! {
        status = child.wait() => {
            let reaped = status.is_ok();
            (status.ok().and_then(|s| s.code()).unwrap_or(1), false, reaped)
        }
        _ = &mut cancel_rx => {
            let _ = child.start_kill();
            (130, true, child.wait().await.is_ok())
        }
    };
    let writer_stopped = reaped && multicc_core::writer_group::stop_owned(pid).await;

    let mut stdout_task = stdout_task;
    let mut stderr_task = stderr_task;
    let (stdout, stderr) = tokio::join!(
        tokio::time::timeout(Duration::from_secs(2), &mut stdout_task),
        tokio::time::timeout(Duration::from_secs(2), &mut stderr_task)
    );
    let (saw_result, result_event, observed_model) =
        stdout
            .ok()
            .and_then(Result::ok)
            .unwrap_or((false, None, model.clone()));
    let stderr_text = stderr.ok().and_then(Result::ok).unwrap_or_default();
    if let Some(ctx) = usage_ctx {
        if saw_result {
            let entries = match result_event.as_ref() {
                Some(val) => extract_claude_result_usage(val, observed_model.as_deref()),
                None => vec![(
                    observed_model.unwrap_or_else(|| "unknown".to_owned()),
                    multicc_core::relay_usage::RelayUsageDelta {
                        turns: 1,
                        requests_without_usage: 1,
                        ..Default::default()
                    },
                )],
            };
            let day = multicc_core::relay_usage::local_day_today();
            tokio::task::spawn_blocking(move || {
                let refs: Vec<(&str, multicc_core::relay_usage::RelayUsageDelta)> =
                    entries.iter().map(|(m, d)| (m.as_str(), *d)).collect();
                if let Err(err) =
                    multicc_core::relay_usage::record_many(&ctx.data_root, &day, &ctx.share, &refs)
                {
                    eprintln!("[multicc-relay] claude relay usage write failed: {err}");
                }
            });
        }
    }
    stdout_task.abort();
    stderr_task.abort();
    reader_task.abort();
    let _ = reader_task.await;
    bridge.shutdown().await;
    if !keep_scratch {
        let _ = std::fs::remove_dir_all(&scratch_dir);
    }

    if !writer_stopped || client_cancelled {
        send_claude_exit(
            &ws_tx,
            writer_turn.as_ref(),
            json!({
                "type":"exit","code":exit_code,"writerStopped":writer_stopped
            }),
        );
    } else {
        if exit_code != 0 && !saw_result {
            let msg = if stderr_text.trim().is_empty() {
                format!("Host 借道 Claude CLI 异常退出（exit {exit_code}）")
            } else {
                format!(
                    "Host 借道 Claude CLI 执行异常（exit {exit_code}）：{}",
                    stderr_text.trim()
                )
            };
            send_claude_error_and_exit_for_turn(&ws_tx, writer_turn.as_ref(), &msg);
        } else {
            send_claude_exit(
                &ws_tx,
                writer_turn.as_ref(),
                json!({ "type": "exit", "code": exit_code, "stderr": stderr_text, "writerStopped": true }),
            );
        }
    }

    drop(ws_tx);
    let _ = writer_task.await;
}

fn extract_claude_result_usage(
    val: &Value,
    fallback_model: Option<&str>,
) -> Vec<(String, multicc_core::relay_usage::RelayUsageDelta)> {
    use multicc_core::relay_usage::RelayUsageDelta;
    let fallback = fallback_model
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("unknown");

    if let Some(model_usage) = val
        .get("modelUsage")
        .and_then(Value::as_object)
        .filter(|m| !m.is_empty())
    {
        let mut keys: Vec<&String> = model_usage.keys().collect();
        keys.sort();
        let mut out = Vec::with_capacity(keys.len());
        for (idx, model_name) in keys.into_iter().enumerate() {
            let row = &model_usage[model_name];
            let read_u64 = |a: &str, b: &str| {
                row.get(a)
                    .or_else(|| row.get(b))
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
            };
            let delta = RelayUsageDelta {
                input_tokens: read_u64("inputTokens", "input_tokens"),
                output_tokens: read_u64("outputTokens", "output_tokens"),
                cache_write: read_u64("cacheCreationInputTokens", "cache_creation_input_tokens"),
                cache_read: read_u64("cacheReadInputTokens", "cache_read_input_tokens"),
                requests: row.get("requests").and_then(Value::as_u64).unwrap_or(0),
                turns: if idx == 0 { 1 } else { 0 },
                requests_without_usage: 0,
            };
            out.push((model_name.clone(), delta));
        }
        return out;
    }

    if let Some(u) = val.get("usage").and_then(Value::as_object) {
        let delta = RelayUsageDelta {
            input_tokens: u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0),
            output_tokens: u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0),
            cache_write: u
                .get("cache_creation_input_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            cache_read: u
                .get("cache_read_input_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            requests: 0,
            turns: 1,
            requests_without_usage: 0,
        };
        if delta.has_tokens() {
            return vec![(fallback.to_owned(), delta)];
        }
    }

    vec![(
        fallback.to_owned(),
        RelayUsageDelta {
            turns: 1,
            requests_without_usage: 1,
            ..Default::default()
        },
    )]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_claude_result_model_usage_and_fallbacks() {
        let multi = json!({
            "type": "result",
            "modelUsage": {
                "claude-sonnet-4": {"inputTokens": 100, "outputTokens": 20, "cacheCreationInputTokens": 10, "cacheReadInputTokens": 50},
                "claude-haiku-4": {"inputTokens": 30, "outputTokens": 5, "cacheCreationInputTokens": 0, "cacheReadInputTokens": 0}
            }
        });
        let entries = extract_claude_result_usage(&multi, Some("ignored"));
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].0, "claude-haiku-4");
        assert_eq!(entries[0].1.turns, 1);
        assert_eq!(entries[0].1.input_tokens, 30);
        assert_eq!(entries[1].0, "claude-sonnet-4");
        assert_eq!(entries[1].1.turns, 0);
        assert_eq!(entries[1].1.cache_read, 50);

        let fallback = json!({
            "type": "result",
            "usage": {"input_tokens": 42, "output_tokens": 8, "cache_creation_input_tokens": 3, "cache_read_input_tokens": 7}
        });
        let entries = extract_claude_result_usage(&fallback, Some("claude-opus-4"));
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].0, "claude-opus-4");
        assert_eq!(entries[0].1.input_tokens, 42);
        assert_eq!(entries[0].1.requests_without_usage, 0);

        let empty = json!({"type": "result"});
        let entries = extract_claude_result_usage(&empty, None);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].0, "unknown");
        assert_eq!(entries[0].1.turns, 1);
        assert_eq!(entries[0].1.requests_without_usage, 1);
    }

    #[test]
    fn parses_claude_cli_relay_paths() {
        assert_eq!(
            parse_cli_turn_provider_id("/claude-proxy/claude-official/remote/cli-turn"),
            Some("claude-official".to_string())
        );
        assert_eq!(
            parse_cli_ping_provider_id("/claude-proxy/acct_1/remote/cli-ping/"),
            Some("acct_1".to_string())
        );
        assert_eq!(
            parse_cli_turn_provider_id("/claude-proxy/claude-official/cli-turn"),
            None
        );
        assert_eq!(
            parse_cli_turn_provider_id("/claude-proxy/claude-official/remote/v1/messages"),
            None
        );
    }
}

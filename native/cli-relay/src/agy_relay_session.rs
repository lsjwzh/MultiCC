//! 反重力（`agy`）借道分享码的 Host 侧路径解析与 WebSocket 会话引擎（无 `App` 依赖）。

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, Response};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::{tungstenite::Message, WebSocketStream};

use multicc_core::account_subscription::valid_account;
use multicc_core::agy_accounts::{self as agy_store, ResolvedAgyAccount};
use multicc_core::agy_remote::{
    build_remote_permissions_settings, wrap_remote_prompt, FILE_MODE_REMOTE_MCP,
};
use multicc_core::egress_plugin::LOOPBACK_NO_PROXY;
use multicc_core::state_file;

use crate::cli_relay_bridge::{
    resolve_host_exec_mcp_bin, serve_admitted_ws, stable_session_scratch_dir, HostRelayBridge,
    RouterContext, RouterMcpSpec, START_FRAME_TIMEOUT,
};

pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("MULTICC_AGY_ACCOUNTS_HOME")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("HOME").filter(|v| !v.is_empty()))
        .or_else(|| std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
        .map(PathBuf::from)
}

pub fn host_agy_bin() -> String {
    crate::cli_bin::resolve_agy_bin_string()
}

/// 解析 `/agy-proxy/<16hex>/turn` 中的 `account_id`。
pub fn parse_turn_account_id(path: &str) -> Option<String> {
    let trimmed = path.trim_end_matches('/');
    let parts: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() == 3
        && parts[0].eq_ignore_ascii_case("agy-proxy")
        && parts[2].eq_ignore_ascii_case("turn")
        && valid_account(parts[1])
    {
        Some(parts[1].to_string())
    } else {
        None
    }
}

/// 解析 `/agy-proxy/<16hex>/ping` 中的 `account_id`。
pub fn parse_ping_account_id(path: &str) -> Option<String> {
    let trimmed = path.trim_end_matches('/');
    let parts: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() == 3
        && parts[0].eq_ignore_ascii_case("agy-proxy")
        && parts[2].eq_ignore_ascii_case("ping")
        && valid_account(parts[1])
    {
        Some(parts[1].to_string())
    } else {
        None
    }
}

/// 解析 `/agy-proxy/<16hex>/quota` 中的 `account_id`。
pub fn parse_quota_account_id(path: &str) -> Option<String> {
    let trimmed = path.trim_end_matches('/');
    let parts: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() == 3
        && parts[0].eq_ignore_ascii_case("agy-proxy")
        && parts[2].eq_ignore_ascii_case("quota")
        && valid_account(parts[1])
    {
        Some(parts[1].to_string())
    } else {
        None
    }
}

/// 解析 `/agy-proxy/<16hex>/models` 中的 `account_id`。
pub fn parse_models_account_id(path: &str) -> Option<String> {
    let trimmed = path.trim_end_matches('/');
    let parts: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() == 3
        && parts[0].eq_ignore_ascii_case("agy-proxy")
        && parts[2].eq_ignore_ascii_case("models")
        && valid_account(parts[1])
    {
        Some(parts[1].to_string())
    } else {
        None
    }
}

pub fn claims_ws(path: &str) -> bool {
    parse_turn_account_id(path).is_some()
}

pub fn claims_ping(path: &str) -> bool {
    parse_ping_account_id(path).is_some()
}

pub fn claims_quota(path: &str) -> bool {
    parse_quota_account_id(path).is_some()
}

pub fn claims_models(path: &str) -> bool {
    parse_models_account_id(path).is_some()
}

/// Upgrade only after the caller has checked the request's scoped relay grant
/// and resolved the account or provider from the same route.
pub fn handle_admitted_ws(
    request: Request<Body>,
    response_headers: &[(String, String)],
    home: PathBuf,
    account_id: String,
    router_mcp: Option<RouterMcpSpec>,
) -> Response<Body> {
    handle_admitted_ws_with_usage(
        request,
        response_headers,
        home,
        account_id,
        router_mcp,
        None,
    )
}

pub fn handle_admitted_ws_with_usage(
    request: Request<Body>,
    response_headers: &[(String, String)],
    home: PathBuf,
    account_id: String,
    router_mcp: Option<RouterMcpSpec>,
    usage_ctx: Option<multicc_core::relay_usage::RelayUsageContext>,
) -> Response<Body> {
    serve_admitted_ws(request, response_headers, move |socket| {
        serve_relay_session_with_router_and_usage(socket, home, account_id, router_mcp, usage_ctx)
    })
}

fn agy_usage_delta_from_value(usage: Option<&Value>) -> multicc_core::relay_usage::RelayUsageDelta {
    use multicc_core::relay_usage::RelayUsageDelta;
    let Some(u) = usage.filter(|v| v.is_object()) else {
        return RelayUsageDelta {
            turns: 1,
            requests_without_usage: 1,
            ..Default::default()
        };
    };
    let read = |a: &str, b: &str| {
        u.get(a)
            .or_else(|| u.get(b))
            .and_then(Value::as_u64)
            .unwrap_or(0)
    };
    let delta = RelayUsageDelta {
        input_tokens: read("input_tokens", "inputTokens"),
        output_tokens: read("output_tokens", "outputTokens"),
        cache_write: read("cache_creation_input_tokens", "cacheWrite"),
        cache_read: read("cache_read_input_tokens", "cacheRead"),
        requests: 0,
        turns: 1,
        requests_without_usage: 0,
    };
    if delta.has_tokens() {
        delta
    } else {
        RelayUsageDelta {
            turns: 1,
            requests_without_usage: 1,
            ..Default::default()
        }
    }
}

fn feed_agy_line(
    decoder: &mut multicc_core::agy_stream::AgyStreamDecoder,
    line: &str,
    saw_result: &mut bool,
    observed_model: &mut Option<String>,
    result_usage: &mut Option<Value>,
    last_live_usage: &mut Option<Value>,
) {
    if line.contains("\"event\":\"result\"") || line.contains("\"event\": \"result\"") {
        *saw_result = true;
    }
    let Ok(raw) = serde_json::from_str::<Value>(line) else {
        return;
    };
    for evt in decoder.decode(&raw) {
        match evt.get("type").and_then(Value::as_str) {
            Some("session_init") => {
                if let Some(m) = evt
                    .get("model")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    *observed_model = Some(m.to_owned());
                }
            }
            Some("live_usage") => {
                if let Some(u) = evt.get("usage").filter(|v| v.is_object()) {
                    *last_live_usage = Some(u.clone());
                }
            }
            Some("result") => {
                *saw_result = true;
                if let Some(u) = evt.get("usage").filter(|v| v.is_object()) {
                    *result_usage = Some(u.clone());
                }
            }
            _ => {}
        }
    }
}

fn ensure_host_relay_mcp_config(
    account_home: &Path,
    router_mcp: Option<&RouterMcpSpec>,
    bridged_mcp_servers: &[String],
) -> Result<(), String> {
    let mcp_bin = resolve_host_exec_mcp_bin()?;
    let cfg_path = account_home
        .join(".gemini")
        .join("config")
        .join("mcp_config.json");
    let mut root = if cfg_path.is_file() {
        let raw = std::fs::read_to_string(&cfg_path)
            .map_err(|err| format!("读取 Host mcp_config.json 失败: {err}"))?;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            json!({})
        } else {
            match serde_json::from_str::<Value>(trimmed) {
                Ok(Value::Object(map)) => Value::Object(map),
                _ => json!({}),
            }
        }
    } else {
        json!({})
    };
    let desired_exec = json!({
        "command": mcp_bin,
        "args": ["host-exec-mcp"],
    });
    let servers = root
        .as_object_mut()
        .expect("object")
        .entry("mcpServers")
        .or_insert_with(|| json!({}));
    if !servers.is_object() {
        *servers = json!({});
    }
    let map = servers.as_object_mut().expect("mcpServers");
    let before = serde_json::to_string(map).unwrap_or_default();
    // 清理上一次回合遗留的 mcp-relay-proxy 条目，再写入本回合需要的外部 MCP
    map.retain(|_, val| {
        val.get("args")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(Value::as_str)
            != Some("mcp-relay-proxy")
    });
    map.insert("multicc_host_exec".to_string(), desired_exec);
    if let Some(spec) = router_mcp {
        map.insert("multicc_router".to_string(), spec.stdio_config());
    } else {
        map.remove("multicc_router");
    }
    for name in bridged_mcp_servers {
        if crate::cli_relay_mcp_tunnel::is_valid_external_mcp_name(name) && !map.contains_key(name)
        {
            map.insert(
                name.clone(),
                json!({
                    "command": mcp_bin,
                    "args": ["mcp-relay-proxy", "--server", name],
                }),
            );
        }
    }
    let after = serde_json::to_string(map).unwrap_or_default();
    if before != after {
        state_file::write_json_atomic(&cfg_path, &root)
            .map_err(|err| format!("写入 Host mcp_config.json 失败: {err}"))?;
    }
    Ok(())
}

fn send_agy_exit(
    tx: &mpsc::UnboundedSender<String>,
    writer_turn: Option<&crate::cli_relay_client::RelayWriterTurn>,
    mut exit: Value,
) {
    if let Some(writer_turn) = writer_turn {
        exit["writerTurn"] = json!(writer_turn);
    }
    let _ = tx.send(exit.to_string());
}

fn send_agy_error_and_exit(tx: &mpsc::UnboundedSender<String>, message: &str) {
    send_agy_error_and_exit_for_turn(tx, None, message);
}

fn send_agy_error_and_exit_for_turn(
    tx: &mpsc::UnboundedSender<String>,
    writer_turn: Option<&crate::cli_relay_client::RelayWriterTurn>,
    message: &str,
) {
    let evt = json!({
        "event": "result",
        "result": {
            "conversation_id": "",
            "status": "ERROR",
            "error": message,
            "finished_reason": "relay_error",
        }
    })
    .to_string();
    let _ = tx.send(json!({ "type": "agy_event", "line": evt }).to_string());
    send_agy_exit(
        tx,
        writer_turn,
        json!({ "type": "exit", "code": 1, "stderr": message, "writerStopped": true }),
    );
}

/// 在已认证的 WebSocket 连接上运行一次 Host 侧 `agy` 回合（单元测试可直接调用）。
pub async fn serve_relay_session<S>(
    socket: WebSocketStream<S>,
    host_home: PathBuf,
    account_id: String,
) where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    serve_relay_session_with_router(socket, host_home, account_id, None).await;
}

/// 在已认证的 WebSocket 连接上运行一次 Host 侧 `agy` 回合，并可选桥接 `multicc_router` MCP。
pub async fn serve_relay_session_with_router<S>(
    socket: WebSocketStream<S>,
    host_home: PathBuf,
    account_id: String,
    router_mcp: Option<RouterMcpSpec>,
) where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    serve_relay_session_with_router_and_usage(socket, host_home, account_id, router_mcp, None)
        .await;
}

pub async fn serve_relay_session_with_router_and_usage<S>(
    socket: WebSocketStream<S>,
    host_home: PathBuf,
    account_id: String,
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

    // 第 1 帧必须是 Client 的 `start` 帧。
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
            send_agy_error_and_exit(&ws_tx, "借道连接未收到有效的启动帧");
            drop(ws_tx);
            let _ = writer_task.await;
            return;
        }
    };

    let start_val: Value = match serde_json::from_str::<Value>(&start_msg) {
        Ok(v) if v.get("type").and_then(Value::as_str) == Some("start") => v,
        _ => {
            send_agy_error_and_exit(&ws_tx, "借道启动帧格式无效");
            drop(ws_tx);
            let _ = writer_task.await;
            return;
        }
    };
    let writer_turn = crate::cli_relay_client::RelayWriterTurn::read(&start_val);
    if start_val.get("writerTurn").is_some() && writer_turn.is_none() {
        send_agy_error_and_exit(&ws_tx, "借道回合标识格式无效");
        drop(ws_tx);
        let _ = writer_task.await;
        return;
    }

    let agy_args: Vec<String> = start_val
        .get("agyArgs")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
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

    // 校验 Host 本地账号存在 + 实时解析 Host 绑定的出口代理（fail-closed）。
    let (account_home, egress_binding) =
        match agy_store::resolve_account(&host_home, Some(&account_id)) {
            Ok(Some(ResolvedAgyAccount::Local {
                home,
                egress_binding,
            })) => (home, egress_binding),
            _ => {
                send_agy_error_and_exit(
                    &ws_tx,
                    &format!("Host 上未找到反重力账号（{account_id}），可能已被删除"),
                );
                drop(ws_tx);
                let _ = writer_task.await;
                return;
            }
        };

    let proxy_url = if let Some(binding) = egress_binding.as_ref() {
        match crate::egress_runtime::resolve_egress_proxy_url(binding).await {
            Ok(url) => Some(url),
            Err(err) => {
                send_agy_error_and_exit(&ws_tx, &format!("Host 账号专用出口不可用：{err}"));
                drop(ws_tx);
                let _ = writer_task.await;
                return;
            }
        }
    } else {
        None
    };

    let active_router_mcp = router_ctx.as_ref().and(router_mcp.as_ref());
    if let Err(err) =
        ensure_host_relay_mcp_config(&account_home, active_router_mcp, &bridged_mcp_servers)
    {
        send_agy_error_and_exit(&ws_tx, &err);
        drop(ws_tx);
        let _ = writer_task.await;
        return;
    }

    let bridge = match HostRelayBridge::start(ws_tx.clone()).await {
        Ok(b) => b,
        Err(err) => {
            send_agy_error_and_exit(&ws_tx, &err);
            drop(ws_tx);
            let _ = writer_task.await;
            return;
        }
    };

    // 为本轮对话创建空隔离目录，禁止 agy 触碰 Host 的任何业务文件。
    let (scratch_dir, _) = stable_session_scratch_dir("agy", &account_id, None, bridge.token());
    let _ = std::fs::create_dir_all(&scratch_dir);
    let _staged_attachments = if attachments.is_empty() {
        None
    } else {
        crate::cli_relay_attachments::stage_attachments_to_dir(
            &scratch_dir,
            bridge.token(),
            &attachments,
        )
        .ok()
    };
    let effective_prompt = match _staged_attachments.as_ref() {
        Some(staged) => {
            crate::cli_relay_attachments::rewrite_prompt_with_staged_paths(&prompt, staged)
        }
        None => prompt,
    };

    let settings_json = build_remote_permissions_settings(FILE_MODE_REMOTE_MCP);
    let skills_block = crate::cli_relay_skills::format_skills_guidance(&skills);
    let prompt_with_skills = if skills_block.is_empty() {
        effective_prompt
    } else {
        format!("{skills_block}\n\n{effective_prompt}")
    };
    let wrapped_prompt = wrap_remote_prompt(
        &prompt_with_skills,
        &local_root,
        &scratch_dir.to_string_lossy(),
        &local_os,
        FILE_MODE_REMOTE_MCP,
    );

    let mut final_args: Vec<String> = Vec::with_capacity(agy_args.len() + 4);
    let mut inserted_settings = false;
    for arg in &agy_args {
        if !inserted_settings && arg == "-p" {
            final_args.push("--settings".to_string());
            final_args.push(settings_json.clone());
            inserted_settings = true;
        }
        final_args.push(arg.clone());
    }
    if !inserted_settings {
        final_args.push("--settings".to_string());
        final_args.push(settings_json);
        final_args.push("-p".to_string());
    }
    final_args.push(wrapped_prompt);

    let agy_bin = host_agy_bin();
    let mut cmd = Command::new(&agy_bin);
    cmd.args(&final_args)
        .current_dir(&scratch_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env_remove("MULTICC_AGY_REMOTE_ACCOUNT_JSON")
        .env_remove("MULTICC_AGY_EGRESS_JSON");
    let iso = agy_store::account_isolation_env(&account_home);
    for (k, v) in iso.set {
        cmd.env(k, v);
    }
    for k in iso.unset {
        cmd.env_remove(k);
    }
    bridge.apply_child_env(
        &mut cmd,
        &local_root,
        &scratch_dir.to_string_lossy(),
        &local_os,
        FILE_MODE_REMOTE_MCP,
        router_ctx.as_ref(),
    );

    if let Some(url) = proxy_url.as_deref() {
        cmd.env("HTTP_PROXY", url)
            .env("HTTPS_PROXY", url)
            .env("ALL_PROXY", url)
            .env("http_proxy", url)
            .env("https_proxy", url)
            .env("all_proxy", url)
            .env("NO_PROXY", LOOPBACK_NO_PROXY)
            .env("no_proxy", LOOPBACK_NO_PROXY);
    }

    #[cfg(unix)]
    cmd.process_group(0);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) => {
            bridge.shutdown().await;
            let _ = std::fs::remove_dir_all(&scratch_dir);
            send_agy_error_and_exit(&ws_tx, &format!("Host 启动 agy 失败（{agy_bin}）: {err}"));
            drop(ws_tx);
            let _ = writer_task.await;
            return;
        }
    };

    let child_stdout = child.stdout.take();
    let child_stderr = child.stderr.take();

    // 读 Client 发回的 host_exec_res / router_tool_* / 监听断连取消。
    let (cancel_tx, mut cancel_rx) = oneshot::channel::<()>();
    let bridge_handle = bridge.handle();
    let reader_task = tokio::spawn(async move {
        while let Some(msg_res) = ws_stream.next().await {
            let Ok(msg) = msg_res else { break };
            match msg {
                Message::Text(text) => {
                    if let Ok(val) = serde_json::from_str::<Value>(&text) {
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

    let initial_model = final_args
        .windows(2)
        .find(|w| w[0] == "--model")
        .map(|w| w[1].trim().to_owned())
        .filter(|s| !s.is_empty());
    let ws_tx_out = ws_tx.clone();
    let stdout_task = tokio::spawn(async move {
        let mut saw_result = false;
        let mut observed_model = initial_model;
        let mut result_usage: Option<Value> = None;
        let mut last_live_usage: Option<Value> = None;
        let mut decoder = multicc_core::agy_stream::AgyStreamDecoder::new();
        if let Some(out) = child_stdout {
            let mut lines = BufReader::new(out).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                feed_agy_line(
                    &mut decoder,
                    &line,
                    &mut saw_result,
                    &mut observed_model,
                    &mut result_usage,
                    &mut last_live_usage,
                );
                if ws_tx_out
                    .send(json!({ "type": "agy_event", "line": line }).to_string())
                    .is_err()
                {
                    break;
                }
            }
        }
        (saw_result, observed_model, result_usage, last_live_usage)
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
    let (saw_result, observed_model, result_usage, last_live_usage) = stdout
        .ok()
        .and_then(Result::ok)
        .unwrap_or((false, None, None, None));
    let stderr_text = stderr.ok().and_then(Result::ok).unwrap_or_default();
    if let Some(ctx) = usage_ctx {
        if saw_result || last_live_usage.is_some() {
            let usage_val = result_usage.or(last_live_usage);
            let delta = agy_usage_delta_from_value(usage_val.as_ref());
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
                    eprintln!("[multicc-relay] agy relay usage write failed: {err}");
                }
            });
        }
    }
    stdout_task.abort();
    stderr_task.abort();
    reader_task.abort();
    let _ = reader_task.await;
    bridge.shutdown().await;
    let _ = std::fs::remove_dir_all(&scratch_dir);

    if !writer_stopped || client_cancelled {
        send_agy_exit(
            &ws_tx,
            writer_turn.as_ref(),
            json!({ "type": "exit", "code": exit_code, "writerStopped": writer_stopped }),
        );
    } else if exit_code != 0 && !saw_result {
        let msg = if stderr_text.trim().is_empty() {
            format!("Host 借道 agy 异常退出（exit {exit_code}）")
        } else {
            format!(
                "Host 借道 agy 执行异常（exit {exit_code}）：{}",
                stderr_text.trim()
            )
        };
        send_agy_error_and_exit_for_turn(&ws_tx, writer_turn.as_ref(), &msg);
    } else {
        send_agy_exit(
            &ws_tx,
            writer_turn.as_ref(),
            json!({ "type": "exit", "code": exit_code, "stderr": stderr_text, "writerStopped": true }),
        );
    }

    drop(ws_tx);
    let _ = writer_task.await;
}

#[cfg(test)]
mod usage_tests {
    use super::*;

    #[test]
    fn agy_decoder_extracts_per_turn_step_usage_on_multi_turn_result() {
        let mut decoder = multicc_core::agy_stream::AgyStreamDecoder::new();
        let mut saw_result = false;
        let mut model = None;
        let mut result_usage = None;
        let mut last_live = None;

        for line in [
            r#"{"event":"init","conversation_id":"c1","init":{"model":"gemini-2.5-pro"}}"#,
            r#"{"event":"step_update","conversation_id":"c1","step_update":{"step_index":1,"step_type":"agent_response","state":"DONE","usage":{"input_tokens":100,"output_tokens":20,"cache_read_tokens":50}}}"#,
            r#"{"event":"step_update","conversation_id":"c1","step_update":{"step_index":2,"step_type":"agent_response","state":"DONE","usage":{"input_tokens":40,"output_tokens":10}}}"#,
            r#"{"event":"result","conversation_id":"c1","result":{"status":"SUCCESS","num_turns":2,"usage":{"input_tokens":9999,"output_tokens":9999}}}"#,
        ] {
            feed_agy_line(
                &mut decoder,
                line,
                &mut saw_result,
                &mut model,
                &mut result_usage,
                &mut last_live,
            );
        }
        assert!(saw_result);
        assert_eq!(model.as_deref(), Some("gemini-2.5-pro"));
        let delta = agy_usage_delta_from_value(result_usage.or(last_live).as_ref());
        assert_eq!(delta.input_tokens, 140);
        assert_eq!(delta.output_tokens, 30);
        assert_eq!(delta.cache_read, 50);
        assert_eq!(delta.turns, 1);
        assert_eq!(delta.requests_without_usage, 0);
    }
}

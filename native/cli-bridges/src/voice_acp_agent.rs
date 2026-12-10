//! Pure-Rust stdio ACP agent invoked by `qwen-audio-agent` via:
//!   ACP_COMMAND=<multicc-gateway>
//!   ACP_ARGS=["voice-acp-agent"]  (or ["voice-acp-agent", "--directory-id", "<dirId>"])
//!
//! Speaks newline-delimited JSON-RPC 2.0 (`@agentclientprotocol/sdk`'s
//! `ndJsonStream`, `protocolVersion = 1`) on stdin/stdout, resolves launch
//! tickets against `MULTICC_BASE_URL`, delivers voice turns to the target chat
//! session over `/ws/chat`, sanitizes the final reply with
//! `multicc_core::voice_speech::sanitize`, and emits `session/update` chunks.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use multicc_core::js::JsString;
use multicc_core::voice_acp::{
    assistant_delta, envelopes, request_text, tool_kind, ADMISSION_DEFAULT, HANDLED, UNCERTAIN,
};
use multicc_core::voice_speech::sanitize as sanitize_speech;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, Mutex, Notify};
use tokio_tungstenite::tungstenite::Message;

const ACP_PROTOCOL_VERSION: u64 = 1;
const MAX_SESSIONS: usize = 32;

struct BridgeSession {
    cancel_notify: Arc<Notify>,
}

struct AgentState {
    base_url: String,
    access_token: Option<String>,
    directory_id: Option<String>,
    http: reqwest::Client,
    sessions: Mutex<HashMap<String, Arc<BridgeSession>>>,
    out_tx: mpsc::UnboundedSender<String>,
}

fn parse_directory_id(args: &[String]) -> Option<String> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--directory-id" {
            if let Some(val) = iter.next() {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
    }
    std::env::var("MULTICC_DIRECTORY_ID")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn random_hex(bytes_len: usize) -> String {
    let mut buf = vec![0u8; bytes_len];
    let _ = getrandom::fill(&mut buf);
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

fn extract_prompt_parts(blocks: &[Value]) -> (String, String) {
    let mut parts = Vec::new();
    for block in blocks {
        let kind = block.get("type").and_then(Value::as_str).unwrap_or("");
        if kind == "text" {
            if let Some(text) = block.get("text").and_then(Value::as_str) {
                parts.push(text.to_string());
            }
        } else if kind == "resource_link" {
            let uri = block.get("uri").and_then(Value::as_str).unwrap_or("");
            let name = block
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(if uri.is_empty() { "resource" } else { uri });
            if !uri.is_empty() {
                parts.push(format!("[{name}]({uri})"));
            }
        }
    }
    let raw = parts.join("\n");
    let (envs, legacy) = envelopes(&JsString::from_rust_str(&raw));
    if envs.is_empty() {
        return (String::new(), legacy.to_string_lossy());
    }
    if envs.len() == 1 {
        let env_str = envs[0].to_string_lossy();
        if let Ok(parsed) = serde_json::from_str::<Value>(&env_str) {
            let launch_id = parsed
                .get("voice_session_id")
                .and_then(Value::as_str)
                .map(|s| s.trim().chars().take(200).collect::<String>())
                .unwrap_or_default();
            let final_asr = parsed
                .pointer("/input/final_asr")
                .and_then(Value::as_str)
                .unwrap_or("");
            let objective = parsed
                .pointer("/input/objective")
                .and_then(Value::as_str)
                .unwrap_or("");
            let text = request_text(
                JsString::from_rust_str(final_asr),
                JsString::from_rust_str(objective),
            )
            .to_string_lossy();
            return (launch_id, text);
        }
    }
    (String::new(), String::new())
}

impl AgentState {
    fn send_json(&self, value: &Value) {
        if let Ok(line) = serde_json::to_string(value) {
            let _ = self.out_tx.send(line);
        }
    }

    fn send_result(&self, id: Value, result: Value) {
        self.send_json(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result,
        }));
    }

    fn send_error(&self, id: Value, code: i64, message: &str) {
        self.send_json(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": code,
                "message": message,
            }
        }));
    }

    fn send_update(&self, session_id: &str, update: Value) {
        self.send_json(&json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": session_id,
                "update": update,
            }
        }));
    }

    async fn resolve_target(&self, launch_id: &str) -> Result<(String, Vec<String>), String> {
        if !launch_id.is_empty() {
            let encoded =
                url::form_urlencoded::byte_serialize(launch_id.as_bytes()).collect::<String>();
            let url = format!(
                "{}/api/v1/voice-gateway/launch/{encoded}",
                self.base_url.trim_end_matches('/')
            );
            let mut req = self.http.get(&url).header("Accept", "application/json");
            if let Some(ref token) = self.access_token {
                req = req.header("Authorization", format!("Bearer {token}"));
            }
            let resp = req
                .send()
                .await
                .map_err(|e| format!("launch resolve failed: {e}"))?;
            let body: Value = resp
                .json()
                .await
                .map_err(|e| format!("launch resolve json failed: {e}"))?;
            if body.get("ok").and_then(Value::as_bool) != Some(true) {
                let code = body
                    .get("code")
                    .or_else(|| body.get("error"))
                    .and_then(Value::as_str)
                    .unwrap_or("voice_launch_unknown");
                return Err(code.to_string());
            }
            let target = body
                .pointer("/context/targetSessionId")
                .and_then(Value::as_str)
                .unwrap_or("__voice_router__")
                .to_string();
            let mut privates = vec![target.clone()];
            for ptr in [
                "/context/cwd",
                "/context/directoryId",
                "/context/commanderSessionId",
            ] {
                if let Some(val) = body.pointer(ptr).and_then(Value::as_str) {
                    if !val.is_empty() {
                        privates.push(val.to_string());
                    }
                }
            }
            return Ok((target, privates));
        }
        if let Some(ref dir_id) = self.directory_id {
            let encoded =
                url::form_urlencoded::byte_serialize(dir_id.as_bytes()).collect::<String>();
            let url = format!(
                "{}/api/v1/directories/{encoded}/voice-gateway",
                self.base_url.trim_end_matches('/')
            );
            let mut req = self.http.get(&url).header("Accept", "application/json");
            if let Some(ref token) = self.access_token {
                req = req.header("Authorization", format!("Bearer {token}"));
            }
            let resp = req
                .send()
                .await
                .map_err(|e| format!("gateway lookup failed: {e}"))?;
            let body: Value = resp
                .json()
                .await
                .map_err(|e| format!("gateway lookup json failed: {e}"))?;
            if let Some(cmd_id) = body
                .pointer("/gateway/commanderSessionId")
                .and_then(Value::as_str)
            {
                return Ok((cmd_id.to_string(), vec![cmd_id.to_string(), dir_id.clone()]));
            }
        }
        Ok((
            "__voice_router__".to_string(),
            vec!["__voice_router__".to_string()],
        ))
    }

    async fn fetch_ws_ticket(&self, path: &str) -> Option<String> {
        let token = self.access_token.as_ref()?;
        let url = format!("{}/api/ws-ticket", self.base_url.trim_end_matches('/'));
        let resp = self
            .http
            .post(&url)
            .header("Authorization", format!("Bearer {token}"))
            .json(&json!({ "path": path }))
            .send()
            .await
            .ok()?;
        let body: Value = resp.json().await.ok()?;
        body.get("ticket")
            .and_then(Value::as_str)
            .map(str::to_owned)
    }

    async fn run_prompt(
        &self,
        session_id: &str,
        blocks: &[Value],
        cancel: Arc<Notify>,
    ) -> Result<Value, String> {
        let (launch_id, text) = extract_prompt_parts(blocks);
        if text.trim().is_empty() {
            return Err("ACP prompt contains no supported content".to_string());
        }
        let (target_session_id, private_values) = self.resolve_target(&launch_id).await?;
        let ws_base = self
            .base_url
            .trim_end_matches('/')
            .replacen("https://", "wss://", 1)
            .replacen("http://", "ws://", 1);
        let encoded_session =
            url::form_urlencoded::byte_serialize(target_session_id.as_bytes()).collect::<String>();
        let ticket = self.fetch_ws_ticket("/ws/chat").await;
        let ws_url = match ticket {
            Some(t) => format!(
                "{ws_base}/ws/chat?session={encoded_session}&ticket={}",
                url::form_urlencoded::byte_serialize(t.as_bytes()).collect::<String>()
            ),
            None => format!("{ws_base}/ws/chat?session={encoded_session}"),
        };

        let (mut ws, _) = tokio::time::timeout(
            Duration::from_secs(15),
            tokio_tungstenite::connect_async(&ws_url),
        )
        .await
        .map_err(|_| "connect /ws/chat timeout".to_string())?
        .map_err(|e| format!("connect /ws/chat failed: {e}"))?;

        let client_msg_id = format!("voice:{target_session_id}:{}", random_hex(12));
        let message_id = format!("voice_msg_{}", random_hex(8));
        ws.send(Message::Text(
            json!({
                "type": "user_message",
                "text": text,
                "clientMsgId": client_msg_id,
            })
            .to_string()
            .into(),
        ))
        .await
        .map_err(|e| format!("send user_message failed: {e}"))?;

        let mut started = false;
        let mut assistant_buf = JsString::new();
        let mut cancelled = false;
        let mut spoken_override: Option<String> = None;
        let mut usage_out: Option<Value> = None;
        let deadline = tokio::time::sleep(Duration::from_millis(ADMISSION_DEFAULT as u64));
        tokio::pin!(deadline);

        loop {
            tokio::select! {
                _ = cancel.notified() => {
                    cancelled = true;
                    let _ = ws.send(Message::Text(
                        json!({ "type": "cancel", "operationId": client_msg_id }).to_string().into()
                    )).await;
                    break;
                }
                _ = &mut deadline => {
                    if spoken_override.is_none() && assistant_buf.is_empty() {
                        spoken_override = Some(UNCERTAIN.to_string());
                    }
                    break;
                }
                frame = ws.next() => {
                    let Some(Ok(msg)) = frame else {
                        if spoken_override.is_none() && assistant_buf.is_empty() {
                            spoken_override = Some(UNCERTAIN.to_string());
                        }
                        break;
                    };
                    let Message::Text(raw_text) = msg else { continue };
                    let Ok(payload) = serde_json::from_str::<Value>(&raw_text) else { continue };
                    let msg_type = payload.get("type").and_then(Value::as_str).unwrap_or("");
                    if msg_type == "chat_msg_meta"
                        && payload.get("role").and_then(Value::as_str) == Some("user")
                        && payload.get("clientMsgId").and_then(Value::as_str) == Some(client_msg_id.as_str())
                    {
                        started = true;
                        continue;
                    }
                    if msg_type == "voice_admission"
                        && payload.get("requestId").and_then(Value::as_str) == Some(client_msg_id.as_str())
                    {
                        if let Some(speech) = payload.get("speechText").and_then(Value::as_str) {
                            if !speech.trim().is_empty() {
                                spoken_override = Some(speech.to_string());
                            }
                        }
                        break;
                    }
                    if !started {
                        continue;
                    }
                    match msg_type {
                        "assistant" => {
                            let snapshot = payload
                                .pointer("/message/textSnapshot")
                                .and_then(Value::as_bool)
                                == Some(true);
                            if let Some(blocks) = payload
                                .pointer("/message/content")
                                .and_then(Value::as_array)
                            {
                                for block in blocks {
                                    match block.get("type").and_then(Value::as_str) {
                                        Some("text") => {
                                            let chunk = block.get("text").and_then(Value::as_str).unwrap_or("");
                                            let (_, next) = assistant_delta(
                                                &assistant_buf,
                                                &JsString::from_rust_str(chunk),
                                                snapshot,
                                            );
                                            assistant_buf = next;
                                        }
                                        Some("tool_use") => {
                                            let id = block
                                                .get("id")
                                                .and_then(Value::as_str)
                                                .filter(|s| !s.is_empty())
                                                .map(str::to_owned)
                                                .unwrap_or_else(|| format!("tool_{}", random_hex(6)));
                                            let name = block
                                                .get("name")
                                                .and_then(Value::as_str)
                                                .unwrap_or("MultiCC tool");
                                            self.send_update(
                                                session_id,
                                                json!({
                                                    "sessionUpdate": "tool_call",
                                                    "toolCallId": id,
                                                    "title": name,
                                                    "name": name,
                                                    "kind": tool_kind(&JsString::from_rust_str(name)),
                                                    "status": "in_progress",
                                                }),
                                            );
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }
                        "assistant_text" => {
                            let chunk = payload.get("text").and_then(Value::as_str).unwrap_or("");
                            let snapshot = payload.get("delta").and_then(Value::as_bool) == Some(false);
                            let (_, next) = assistant_delta(
                                &assistant_buf,
                                &JsString::from_rust_str(chunk),
                                snapshot,
                            );
                            assistant_buf = next;
                        }
                        "user" => {
                            if let Some(blocks) = payload
                                .pointer("/message/content")
                                .and_then(Value::as_array)
                            {
                                for block in blocks {
                                    if block.get("type").and_then(Value::as_str) == Some("tool_result") {
                                        if let Some(id) = block.get("tool_use_id").and_then(Value::as_str) {
                                            let is_err = block.get("is_error").and_then(Value::as_bool) == Some(true);
                                            self.send_update(
                                                session_id,
                                                json!({
                                                    "sessionUpdate": "tool_call_update",
                                                    "toolCallId": id,
                                                    "status": if is_err { "failed" } else { "completed" },
                                                }),
                                            );
                                        }
                                    }
                                }
                            }
                        }
                        "result" => {
                            if let Some(u) = payload.get("usage").and_then(Value::as_object) {
                                let total = u.get("total_tokens").or_else(|| u.get("totalTokens")).and_then(Value::as_u64).unwrap_or(0);
                                if total > 0 {
                                    usage_out = Some(json!({
                                        "totalTokens": total,
                                        "inputTokens": u.get("input_tokens").or_else(|| u.get("inputTokens")).and_then(Value::as_u64).unwrap_or(0),
                                        "outputTokens": u.get("output_tokens").or_else(|| u.get("outputTokens")).and_then(Value::as_u64).unwrap_or(0),
                                    }));
                                }
                            }
                            break;
                        }
                        "error" => {
                            if spoken_override.is_none() && assistant_buf.is_empty() {
                                spoken_override = Some(UNCERTAIN.to_string());
                            }
                            break;
                        }
                        _ => {}
                    }
                }
            }
        }

        let _ = ws.close(None).await;

        if !cancelled {
            let priv_js: Vec<JsString> = private_values
                .iter()
                .map(|s| JsString::from_rust_str(s))
                .collect();
            let raw_speech = spoken_override.unwrap_or_else(|| assistant_buf.to_string_lossy());
            let sanitized =
                sanitize_speech(&JsString::from_rust_str(&raw_speech), &priv_js).to_string_lossy();
            let spoken = if sanitized.trim().is_empty() {
                HANDLED.to_string()
            } else {
                sanitized
            };
            self.send_update(
                session_id,
                json!({
                    "sessionUpdate": "agent_message_chunk",
                    "messageId": message_id,
                    "content": { "type": "text", "text": spoken },
                }),
            );
        }

        let mut res = json!({
            "stopReason": if cancelled { "cancelled" } else { "end_turn" },
        });
        if let Some(u) = usage_out {
            res["usage"] = u;
        }
        Ok(res)
    }
}

pub async fn serve(args: &[String]) -> i32 {
    let base_url = std::env::var("MULTICC_BASE_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "http://127.0.0.1:3000".to_string());
    let access_token = std::env::var("MULTICC_ACCESS_TOKEN")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let directory_id = parse_directory_id(args);

    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
    tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(line) = out_rx.recv().await {
            if stdout.write_all(line.as_bytes()).await.is_err()
                || stdout.write_all(b"\n").await.is_err()
                || stdout.flush().await.is_err()
            {
                break;
            }
        }
    });

    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());

    let state = Arc::new(AgentState {
        base_url,
        access_token,
        directory_id,
        http,
        sessions: Mutex::new(HashMap::new()),
        out_tx,
    });

    let stdin = tokio::io::stdin();
    let mut lines = BufReader::new(stdin).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let method = msg
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let id = msg.get("id").cloned();
        let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));

        match method.as_str() {
            "initialize" => {
                let Some(id) = id else { continue };
                let requested = params
                    .get("protocolVersion")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                if requested != ACP_PROTOCOL_VERSION {
                    state.send_error(id, -32602, &format!("unsupported ACP protocol {requested}"));
                    continue;
                }
                let meta = match state.directory_id {
                    Some(ref dir) => json!({
                        "directoryId": dir,
                        "taskAuthority": "multicc-task-board",
                        "qwenExternalMcp": "ignored",
                    }),
                    None => json!({
                        "routing": "voice-launch",
                        "taskAuthority": "multicc-task-board",
                        "qwenExternalMcp": "ignored",
                    }),
                };
                let title = if state.directory_id.is_some() {
                    "MultiCC Fleet Voice Gateway"
                } else {
                    "MultiCC Voice Gateway"
                };
                state.send_result(
                    id,
                    json!({
                        "protocolVersion": ACP_PROTOCOL_VERSION,
                        "agentCapabilities": {
                            "loadSession": false,
                            "promptCapabilities": {
                                "image": false,
                                "audio": false,
                                "embeddedContext": false,
                            },
                            "sessionCapabilities": {
                                "resume": {},
                                "close": {},
                            },
                        },
                        "agentInfo": {
                            "name": "multicc-voice-gateway",
                            "title": title,
                            "version": "1.0.0",
                        },
                        "_meta": {
                            "multicc": meta,
                        }
                    }),
                );
            }
            "session/new" => {
                let Some(id) = id else { continue };
                let mut sessions = state.sessions.lock().await;
                if sessions.len() >= MAX_SESSIONS {
                    state.send_error(id, -32000, "ACP session limit reached");
                    continue;
                }
                let session_id = format!("voice-acp-{}", random_hex(12));
                sessions.insert(
                    session_id.clone(),
                    Arc::new(BridgeSession {
                        cancel_notify: Arc::new(Notify::new()),
                    }),
                );
                let meta = match state.directory_id {
                    Some(ref dir) => json!({
                        "directoryId": dir,
                        "taskAuthority": "multicc-task-board",
                    }),
                    None => json!({
                        "routing": "voice-launch",
                        "taskAuthority": "multicc-task-board",
                    }),
                };
                state.send_result(
                    id,
                    json!({
                        "sessionId": session_id,
                        "_meta": { "multicc": meta },
                    }),
                );
            }
            "session/resume" => {
                let Some(id) = id else { continue };
                let session_id = params
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if session_id.is_empty() {
                    state.send_error(id, -32602, "ACP resume requires sessionId");
                    continue;
                }
                let mut sessions = state.sessions.lock().await;
                sessions.insert(
                    session_id,
                    Arc::new(BridgeSession {
                        cancel_notify: Arc::new(Notify::new()),
                    }),
                );
                state.send_result(id, json!({}));
            }
            "session/close" => {
                let session_id = params
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if let Some(session) = state.sessions.lock().await.remove(&session_id) {
                    session.cancel_notify.notify_waiters();
                }
                if let Some(id) = id {
                    state.send_result(id, json!({}));
                }
            }
            "session/cancel" => {
                let session_id = params
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if let Some(session) = state.sessions.lock().await.get(&session_id).cloned() {
                    session.cancel_notify.notify_waiters();
                }
                if let Some(id) = id {
                    state.send_result(id, json!({ "ok": true }));
                }
            }
            "session/prompt" => {
                let Some(id) = id else { continue };
                let session_id = params
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let blocks = params
                    .get("prompt")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let session = state.sessions.lock().await.get(&session_id).cloned();
                let Some(session) = session else {
                    state.send_error(id, -32001, &format!("ACP session {session_id} not found"));
                    continue;
                };
                let state = Arc::clone(&state);
                tokio::spawn(async move {
                    match state
                        .run_prompt(&session_id, &blocks, Arc::clone(&session.cancel_notify))
                        .await
                    {
                        Ok(result) => state.send_result(id, result),
                        Err(err) => state.send_error(id, -32002, &err),
                    }
                });
            }
            _ => {
                if let Some(id) = id {
                    state.send_error(id, -32601, &format!("Method not found: {method}"));
                }
            }
        }
    }
    0
}

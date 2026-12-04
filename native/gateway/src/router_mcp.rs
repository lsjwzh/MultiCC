//! Line-delimited MCP transport for the turn-scoped Router tools.

use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use multicc_core::{
    js::serde::{js_string, truthy},
    router_mcp_catalog::catalog,
};
use reqwest::header::HeaderValue;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;

pub const COMMAND: &str = "router-mcp";
pub const TOOL_PATH: &str = "/api/internal/router-tools/";
pub const CAPABILITY_HEADER: &str = "x-multicc-router-capability";

const TOOL_TIMEOUT: Duration = Duration::from_secs(21_660);
const NDJSON: &str = "application/x-ndjson";
const INTERRUPTED: &str = concat!(
    "The router call ended without a terminal receipt. This does not cancel an admitted dispatch. ",
    "Call dispatch_status (filter by target_session_id if operation_id is unknown); ",
    "do not re-route until the original is terminal or dispatch_cancel succeeds."
);

struct Bridge {
    endpoint: SocketAddr,
    capability: HeaderValue,
    client: reqwest::Client,
}

// The launcher supplies the address and capability together. Do not resolve any
// names through DNS or permit URL components that can alter the HTTP target.
pub(crate) fn loopback_endpoint(origin: &str) -> Option<SocketAddr> {
    let authority = origin.strip_prefix("http://")?.trim_end_matches('/');
    let endpoint = if let Some(port) = authority.strip_prefix("localhost:") {
        SocketAddr::from(([127, 0, 0, 1], port.parse().ok()?))
    } else if authority == "localhost" {
        SocketAddr::from(([127, 0, 0, 1], 80))
    } else {
        authority.parse::<SocketAddr>().ok().or_else(|| {
            let host = authority
                .strip_prefix('[')
                .and_then(|rest| rest.strip_suffix(']'))
                .unwrap_or(authority);
            host.parse::<IpAddr>()
                .ok()
                .map(|ip| SocketAddr::new(ip, 80))
        })?
    };
    match endpoint {
        SocketAddr::V4(addr) if addr.ip().octets() == [127, 0, 0, 1] && addr.port() != 0 => {
            Some(endpoint)
        }
        SocketAddr::V6(addr)
            if addr.ip().is_loopback() && addr.scope_id() == 0 && addr.port() != 0 =>
        {
            Some(endpoint)
        }
        _ => None,
    }
}

impl Bridge {
    fn from_env() -> Option<Self> {
        let endpoint = loopback_endpoint(&std::env::var("MULTICC_BASE_URL").ok()?)?;
        let token = std::env::var("MULTICC_ROUTER_CAPABILITY").ok()?;
        if token.is_empty() || token.bytes().any(|byte| !byte.is_ascii_graphic()) {
            return None;
        }
        let mut capability = HeaderValue::from_bytes(token.as_bytes()).ok()?;
        capability.set_sensitive(true);
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(TOOL_TIMEOUT)
            .build()
            .ok()?;
        Some(Self {
            endpoint,
            capability,
            client,
        })
    }

    async fn call(
        &self,
        name: &str,
        args: Value,
        output: &mpsc::Sender<Value>,
        token: &Value,
    ) -> Result<Value, Value> {
        let response = self
            .client
            .post(format!("http://{}{TOOL_PATH}{name}", self.endpoint))
            .header(CAPABILITY_HEADER, self.capability.clone())
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(json!({"arguments": args}).to_string())
            .send()
            .await
            .map_err(|err| {
                if err.is_connect() || err.is_builder() {
                    failure("router_error", "MultiCC router connection failed", None)
                } else {
                    interrupted()
                }
            })?;
        let status = response.status();
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        if status.is_success() && content_type.to_ascii_lowercase().contains(NDJSON) {
            return read_stream(response, output, token).await;
        }
        let bytes = response.bytes().await.map_err(|_| interrupted())?;
        let payload: Value = match serde_json::from_slice(&bytes) {
            Ok(value) => value,
            Err(_) if status.is_success() => return Err(interrupted()),
            Err(_) => Value::Null,
        };
        if !status.is_success() {
            let code = payload["code"].as_str().unwrap_or("router_error");
            if code == "tool_call_cancelled" {
                return Err(interrupted());
            }
            let detail = [&payload["error"], &payload["message"]]
                .into_iter()
                .find(|v| truthy(v));
            let message = detail
                .map(|v| format!("{code}: {}", js_string(v)))
                .unwrap_or_else(|| code.to_owned());
            return Err(failure(code, &message, payload["retryable"].as_bool()));
        }
        Ok(payload.get("result").cloned().unwrap_or(payload))
    }
}

fn failure(code: &str, message: &str, retryable: Option<bool>) -> Value {
    let mut value = json!({"ok": false, "code": code, "message": message});
    if let Some(retryable) = retryable {
        value["retryable"] = json!(retryable);
    }
    value
}

fn interrupted() -> Value {
    let mut value = failure("router_call_interrupted", INTERRUPTED, None);
    value["recovery_tool"] = json!("dispatch_status");
    value
}

async fn read_stream(
    mut response: reqwest::Response,
    output: &mpsc::Sender<Value>,
    token: &Value,
) -> Result<Value, Value> {
    let mut pending = Vec::new();
    let mut result = None;
    let mut progress = 0;
    while let Some(chunk) = response.chunk().await.map_err(|_| interrupted())? {
        let mut consumed = 0;
        pending.extend_from_slice(&chunk);
        for line in pending.split_inclusive(|byte| *byte == b'\n') {
            if !line.ends_with(b"\n") {
                break;
            }
            stream_frame(line, &mut result, &mut progress, output, token).await?;
            consumed += line.len();
        }
        pending.drain(..consumed);
    }
    stream_frame(&pending, &mut result, &mut progress, output, token).await?;
    result.ok_or_else(interrupted)
}

async fn stream_frame(
    line: &[u8],
    result: &mut Option<Value>,
    progress: &mut u64,
    output: &mpsc::Sender<Value>,
    token: &Value,
) -> Result<(), Value> {
    if line.iter().all(u8::is_ascii_whitespace) {
        return Ok(());
    }
    let frame: Value = serde_json::from_slice(line)
        .map_err(|_| failure("router_error", "Invalid router stream frame", None))?;
    match frame["type"].as_str() {
        Some("progress") if !token.is_null() => {
            let update = &frame["progress"];
            let message = [&update["message"], &update["kind"]]
                .into_iter()
                .find(|v| truthy(v))
                .map(js_string)
                .unwrap_or_else(|| "worker progress".to_owned());
            *progress += 1;
            let _ = output
                .send(
                    json!({"jsonrpc": "2.0", "method": "notifications/progress", "params": {
                        "progressToken": token, "progress": *progress, "message": message,
                    }}),
                )
                .await;
        }
        Some("result") => *result = frame.get("result").cloned(),
        Some("error") => {
            let code = frame["code"].as_str().unwrap_or("router_error");
            if code == "tool_call_cancelled" {
                return Err(interrupted());
            }
            return Err(failure(
                code,
                frame["message"].as_str().unwrap_or(code),
                frame["retryable"].as_bool(),
            ));
        }
        _ => {}
    }
    Ok(())
}

fn reply(id: Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn rpc_error(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

fn tool_reply(id: Value, outcome: Result<Value, Value>) -> Value {
    let is_error = outcome.is_err();
    let result = outcome.unwrap_or_else(|error| error);
    reply(
        id,
        json!({
            "content": [{"type": "text", "text": result.to_string()}],
            "structuredContent": result,
            "isError": is_error,
        }),
    )
}

async fn run() -> io::Result<()> {
    let tools = catalog(std::env::var("MULTICC_IMAGE_BRIDGE").as_deref() == Ok("1"));
    let bridge = Arc::new(Bridge::from_env());
    let (output, mut messages) = mpsc::channel::<Value>(64);
    let mut writer = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(message) = messages.recv().await {
            stdout.write_all(message.to_string().as_bytes()).await?;
            stdout.write_all(b"\n").await?;
            stdout.flush().await?;
        }
        Ok::<(), io::Error>(())
    });
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut jobs = JoinSet::new();
    let mut pending: HashMap<String, Option<oneshot::Sender<()>>> = HashMap::new();
    loop {
        let line = tokio::select! {
            biased;
            written = &mut writer => return written.map_err(io::Error::other)?,
            completed = jobs.join_next(), if !jobs.is_empty() => {
                if let Some(Ok(id)) = completed { pending.remove(&id); }
                continue;
            }
            line = lines.next_line() => line?,
        };
        let Some(line) = line else { break };
        let Ok(request) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if request["jsonrpc"] != "2.0" {
            continue;
        }
        let Some(method) = request["method"].as_str() else {
            continue;
        };
        let params = &request["params"];
        if method == "notifications/cancelled" {
            if let Some(cancel) = pending
                .get_mut(&params["requestId"].to_string())
                .and_then(Option::take)
            {
                let _ = cancel.send(());
            }
            continue;
        }
        let id = request["id"].clone();
        if id.is_null() {
            continue;
        }
        let message = match method {
            "initialize" => reply(
                id,
                json!({
                    "protocolVersion": if truthy(&params["protocolVersion"]) { params["protocolVersion"].clone() } else { json!("2025-06-18") },
                    "capabilities": {"tools": {"listChanged": false}},
                    "serverInfo": {"name": tools["name"], "version": tools["version"]},
                }),
            ),
            "ping" => reply(id, json!({})),
            "tools/list" => reply(id, json!({"tools": tools["tools"]})),
            "tools/call" => {
                let name = params["name"].as_str().unwrap_or_default();
                let known = ["tools", "hidden"].into_iter().any(|set| {
                    tools[set]
                        .as_array()
                        .is_some_and(|tools| tools.iter().any(|tool| tool["name"] == name))
                });
                if !known {
                    tool_reply(id, Err(json!({"ok": false, "code": "unknown_tool"})))
                } else {
                    let key = id.to_string();
                    if pending.contains_key(&key) {
                        if output
                            .send(rpc_error(id, -32600, "Request id already in use"))
                            .await
                            .is_err()
                        {
                            break;
                        }
                        continue;
                    }
                    let (cancel, mut cancelled) = oneshot::channel();
                    pending.insert(key.clone(), Some(cancel));
                    let name = name.to_owned();
                    let bridge = bridge.clone();
                    let output = output.clone();
                    let arguments = if truthy(&params["arguments"]) {
                        params["arguments"].clone()
                    } else {
                        json!({})
                    };
                    let token = params["_meta"]["progressToken"].clone();
                    jobs.spawn(async move {
                        let call = async {
                            match bridge.as_ref() {
                                Some(bridge) => {
                                    bridge.call(&name, arguments, &output, &token).await
                                }
                                None => Err(failure(
                                    "router_error",
                                    "MultiCC router environment is unavailable",
                                    None,
                                )),
                            }
                        };
                        let outcome = tokio::select! {
                            biased;
                            _ = &mut cancelled => Err(interrupted()),
                            result = call => result,
                        };
                        let _ = output.send(tool_reply(id, outcome)).await;
                        key
                    });
                    continue;
                }
            }
            _ => rpc_error(id, -32601, "Method not found"),
        };
        if output.send(message).await.is_err() {
            break;
        }
    }
    while !jobs.is_empty() {
        tokio::select! {
            written = &mut writer => return written.map_err(io::Error::other)?,
            _ = jobs.join_next() => {}
        }
    }
    drop(output);
    writer.await.map_err(io::Error::other)?
}

pub async fn serve() -> i32 {
    if run().await.is_err() {
        eprintln!("[router-mcp] stdio transport failed");
        return 1;
    }
    0
}

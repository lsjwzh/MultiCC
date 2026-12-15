//! loopback WebSocket 入口：让 Puppeteer（`browserWSEndpoint`）、Playwright
//! （`connectOverCDP`）、chrome-devtools-mcp（`--wsEndpoint`）和随手写的 Python
//! websocket 脚本不改代码就走网关 —— 它们本来就说原生 CDP over WebSocket。最初
//! 把用户点到崩溃的，正是一个「每个动作新开一条 WS」的 Python 脚本。
//!
//! 地址：`ws://127.0.0.1:<port>/cdp/<token>?ws=<上游 wsUrl>` 或 `?activePort=default`，
//! 可加 `&lane=<名字>&ttl=<秒>`。用 `multicc-cdpd endpoint` 取（它会顺便拉起网关）。
//!
//! 安全：只绑 127.0.0.1；路径带随机 token，只写在 0600 的 endpoint.json 里、经 0600
//! 的本地 socket 才拿得到（挡住同机其他用户）；带 Origin 头的握手一律拒绝 —— 网页能
//! 连 ws://127.0.0.1，Origin 是区分它们与本地程序的可靠信号，Chrome 自己的调试端口
//! 也是这么防的。

use std::sync::{Arc, Mutex};

use futures_util::{SinkExt, StreamExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::Message;

use crate::daemon::{self, Attached, Daemon};
use crate::log::now_ms;
use crate::pool::{resolve_url_with_bridge, validate, BridgeClientInfo, Refusal};
use crate::router::JoinOptions;
use crate::upstream::{ws_config, Cmd, ConnMsg};

pub struct FrontInfo {
    pub port: u16,
    pub token: String,
}

impl FrontInfo {
    pub fn base(&self) -> String {
        format!("ws://127.0.0.1:{}/cdp/{}", self.port, self.token)
    }

    pub fn bridge_base(&self) -> String {
        format!("ws://127.0.0.1:{}/bridge/{}", self.port, self.token)
    }
}

pub async fn bind() -> std::io::Result<(TcpListener, FrontInfo)> {
    let port = std::env::var("MULTICC_CDP_WS_PORT")
        .ok()
        .and_then(|v| v.trim().parse::<u16>().ok())
        .unwrap_or(0);
    let listener = TcpListener::bind(("127.0.0.1", port)).await?;
    let port = listener.local_addr()?.port();
    let mut bytes = [0u8; 24];
    getrandom::fill(&mut bytes).map_err(|e| std::io::Error::other(e.to_string()))?;
    let token = bytes.iter().map(|b| format!("{b:02x}")).collect();
    Ok((listener, FrontInfo { port, token }))
}

pub async fn serve(listener: TcpListener, daemon: Arc<Daemon>) {
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                tokio::spawn(handle(stream, daemon.clone()));
            }
            Err(error) => {
                crate::log!("websocket accept failed: {error}");
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
        }
    }
}

struct Target {
    url: String,
    force: bool,
    options: JoinOptions,
}

enum Route {
    Cdp(Target),
    Bridge(BridgeClientInfo),
}

// ErrorResponse 的大小由 tungstenite 的回调签名决定，不是我们能挑的。
#[allow(clippy::result_large_err)]
async fn handle(stream: TcpStream, daemon: Arc<Daemon>) {
    let Some(front) = daemon.front.get() else {
        return;
    };
    let expected_cdp = format!("/cdp/{}", front.token);
    let expected_bridge = format!("/bridge/{}", front.token);
    let parsed: Arc<Mutex<Option<Route>>> = Arc::new(Mutex::new(None));
    let slot = parsed.clone();
    let allow_remote = daemon.pool.allow_remote();
    let bridge_connected = daemon.pool.bridge_connected();
    let callback = move |request: &Request,
                         response: Response|
          -> Result<Response, ErrorResponse> {
        let req_path = request.uri().path().as_bytes();
        if constant_time_eq(req_path, expected_cdp.as_bytes()) {
            if request.headers().contains_key(http::header::ORIGIN) {
                return Err(reject(
                    403,
                    "requests with an Origin header are refused: multicc-cdpd only serves local programs",
                ));
            }
            let target = parse_query_with_bridge(
                request.uri().query().unwrap_or(""),
                allow_remote,
                bridge_connected,
            )
            .map_err(|refusal| reject(400, &refusal.detail))?;
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(Route::Cdp(target));
            Ok(response)
        } else if constant_time_eq(req_path, expected_bridge.as_bytes()) {
            let origin = request
                .headers()
                .get(http::header::ORIGIN)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            if let Some(ref origin_str) = origin {
                if !is_allowed_bridge_origin(origin_str) {
                    return Err(reject(
                        403,
                        "requests from web origins are refused on /bridge: only local or chrome-extension:// clients are allowed",
                    ));
                }
            }
            let user_agent = request
                .headers()
                .get(http::header::USER_AGENT)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            let info = parse_bridge_info(
                request.uri().query().unwrap_or(""),
                origin,
                user_agent,
            );
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(Route::Bridge(info));
            Ok(response)
        } else {
            Err(reject(404, "not found"))
        }
    };
    let Ok(socket) =
        tokio_tungstenite::accept_hdr_async_with_config(stream, callback, Some(ws_config())).await
    else {
        return;
    };
    let Some(route) = parsed.lock().unwrap_or_else(|e| e.into_inner()).take() else {
        return;
    };
    let (mut sink, mut stream) = socket.split();

    let target = match route {
        Route::Bridge(info) => {
            crate::log!(
                "[extension://bridge] connected (client={:?} version={:?} ext={:?})",
                info.client,
                info.version,
                info.extension_id
            );
            daemon
                .pool
                .register_bridge(Box::pin(sink), Box::pin(stream), info);
            return;
        }
        Route::Cdp(target) => target,
    };

    let Attached {
        actor,
        conn,
        mut rx,
        _guard,
    } = match daemon
        .attach(&target.url, target.force, target.options)
        .await
    {
        Ok(attached) => attached,
        Err(refusal) => {
            let _ = sink
                .send(Message::Close(Some(close_frame(Some(refusal.body())))))
                .await;
            return;
        }
    };

    let mut writer_task = tokio::spawn(async move {
        while let Some(message) = rx.recv().await {
            match message {
                ConnMsg::Line(line) => {
                    if sink.send(Message::Text(line.into())).await.is_err() {
                        return;
                    }
                }
                ConnMsg::Close(reason) => {
                    let _ = sink.send(Message::Close(Some(close_frame(reason)))).await;
                    return;
                }
            }
        }
        let _ = sink.close().await;
    });
    loop {
        tokio::select! {
            message = stream.next() => {
                let text = match message {
                    Some(Ok(Message::Text(text))) => text.to_string(),
                    Some(Ok(Message::Binary(bytes))) => match String::from_utf8(bytes.to_vec()) {
                        Ok(text) => text,
                        Err(_) => continue,
                    },
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                    Some(Ok(_)) => continue,
                };
                if actor.send(Cmd::Frame { conn, text }).await.is_err() {
                    break;
                }
            }
            _ = &mut writer_task => break,
        }
    }
    let _ = actor.send(Cmd::Leave { conn }).await;
    writer_task.abort();
}

#[cfg(test)]
fn parse_query(query: &str, allow_remote: bool) -> Result<Target, Refusal> {
    parse_query_with_bridge(query, allow_remote, false)
}

fn parse_query_with_bridge(
    query: &str,
    allow_remote: bool,
    bridge_connected: bool,
) -> Result<Target, Refusal> {
    let mut ws = None;
    let mut active_port = None;
    let mut lane = None;
    let mut ttl_ms = None;
    let mut force = false;
    let mut allow_close = false;
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let value = percent_decode(value);
        match key {
            "ws" | "wsUrl" => ws = Some(value),
            "activePort" => active_port = Some(value),
            "lane" => lane = Some(value),
            "ttl" => ttl_ms = value.parse::<u64>().ok().map(|s| s.saturating_mul(1000)),
            "force" => force = value == "1" || value == "true",
            "allowBrowserClose" => allow_close = value == "1" || value == "true",
            _ => {}
        }
    }
    let url = resolve_url_with_bridge(ws.as_deref(), active_port.as_deref(), bridge_connected)?;
    // 握手阶段就拒掉，而不是先升级成 WebSocket 再关。
    validate(&url, allow_remote)?;
    let options = daemon::join_options(lane.as_deref(), ttl_ms, allow_close, false)?;
    Ok(Target {
        url,
        force,
        options,
    })
}

fn is_allowed_bridge_origin(origin: &str) -> bool {
    let lower = origin.trim().to_ascii_lowercase();
    lower.starts_with("chrome-extension://")
        || lower.starts_with("edge-extension://")
        || lower.starts_with("extension://")
}

fn parse_bridge_info(
    query: &str,
    origin: Option<String>,
    user_agent: Option<String>,
) -> BridgeClientInfo {
    let mut client = None;
    let mut version = None;
    let mut browser = None;
    let mut extension_id = None;
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let value = percent_decode(value);
        if value.trim().is_empty() {
            continue;
        }
        match key {
            "client" | "name" => client = Some(value),
            "version" => version = Some(value),
            "browser" => browser = Some(value),
            "extensionId" | "extId" => extension_id = Some(value),
            _ => {}
        }
    }
    if extension_id.is_none() {
        if let Some(ref orig) = origin {
            if let Some(rest) = orig
                .strip_prefix("chrome-extension://")
                .or_else(|| orig.strip_prefix("edge-extension://"))
                .or_else(|| orig.strip_prefix("extension://"))
            {
                let id = rest.trim_end_matches('/');
                if !id.is_empty() {
                    extension_id = Some(id.to_string());
                }
            }
        }
    }
    BridgeClientInfo {
        client: client.or_else(|| Some("multicc-cdp-bridge".into())),
        version,
        browser,
        extension_id,
        origin,
        user_agent,
        connected_at: now_ms(),
    }
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        match (
            bytes[index],
            bytes.get(index + 1).copied().and_then(hex),
            bytes.get(index + 2).copied().and_then(hex),
        ) {
            (b'%', Some(high), Some(low)) => {
                out.push((high * 16 + low) as u8);
                index += 3;
            }
            (byte, _, _) => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            == 0
}

fn reject(status: u16, message: &str) -> ErrorResponse {
    let mut response = ErrorResponse::new(Some(message.to_string()));
    *response.status_mut() =
        http::StatusCode::from_u16(status).unwrap_or(http::StatusCode::BAD_REQUEST);
    response
}

/// close reason 上限 123 字节：从控制消息里取 detail，按字符边界截断。
fn close_frame(reason: Option<String>) -> CloseFrame {
    let text = reason
        .as_deref()
        .and_then(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .map(|value| {
            let code = value["error"].as_str().unwrap_or("closed").to_string();
            match value["detail"].as_str() {
                Some(detail) => format!("{code}: {detail}"),
                None => code,
            }
        })
        .unwrap_or_else(|| "closed".into());
    let mut end = text.len().min(120);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    CloseFrame {
        code: CloseCode::Error,
        reason: text[..end].to_string().into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queries_carry_the_upstream_and_lane() {
        let target = parse_query(
            "ws=ws%3A%2F%2F127.0.0.1%3A9222%2Fdevtools%2Fbrowser%2Fab&lane=job-1&ttl=30",
            false,
        )
        .unwrap();
        assert_eq!(target.url, "ws://127.0.0.1:9222/devtools/browser/ab");
        assert_eq!(target.options.lane.as_deref(), Some("job-1"));
        assert_eq!(target.options.ttl_ms, 30_000);
        assert!(!target.options.control, "WebSocket clients speak plain CDP");
        assert!(
            parse_query("lane=x", false).is_err(),
            "an upstream is required"
        );
        assert!(
            parse_query("ws=ws://example.com:1/x", false).is_err(),
            "remote Chrome is refused"
        );
        assert!(parse_query("ws=ws://127.0.0.1:1/x&lane=bad%20name", false).is_err());
    }

    #[test]
    fn close_reasons_fit_the_websocket_limit() {
        let long = crate::wire::error_body("chrome_rejected", &"界".repeat(100));
        let frame = close_frame(Some(long));
        assert!(frame.reason.len() <= 123);
        assert!(frame.reason.starts_with("chrome_rejected: "));
    }

    #[test]
    fn bridge_origin_policy_allows_extensions_and_blocks_web_origins() {
        assert!(is_allowed_bridge_origin("chrome-extension://abcdefghijklmnop"));
        assert!(is_allowed_bridge_origin("edge-extension://1234"));
        assert!(is_allowed_bridge_origin("extension://custom"));
        assert!(!is_allowed_bridge_origin("https://evil.example"));
        assert!(!is_allowed_bridge_origin("http://127.0.0.1:8080"));
        assert!(!is_allowed_bridge_origin("null"));
    }

    #[tokio::test]
    async fn extension_bridge_end_to_end_cdp_multiplexing_and_cleanup() {
        use serde_json::{json, Value};
        use tokio::time::{timeout, Duration};
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;

        let dir = std::env::temp_dir().join(format!(
            "multicc-cdpd-bridge-e2e-{}",
            std::process::id()
        ));
        let paths = crate::paths::Paths {
            socket: dir.join("cdp.sock"),
            lock: dir.join("cdpd.lock"),
            log: dir.join("cdpd.log"),
            endpoint: dir.join("endpoint.json"),
            dir,
        };
        let daemon = Daemon::new(paths);
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let token = "testbridgetoken0123456789abcdef".to_string();
        let _ = daemon.front.set(FrontInfo {
            port,
            token: token.clone(),
        });
        let server_task = tokio::spawn(serve(listener, daemon.clone()));

        // 1. Web origin on /bridge/<token> must be rejected with 403.
        let mut bad_origin_req = format!("ws://127.0.0.1:{port}/bridge/{token}")
            .into_client_request()
            .unwrap();
        bad_origin_req
            .headers_mut()
            .insert("Origin", "https://evil.example".parse().unwrap());
        let err = tokio_tungstenite::connect_async(bad_origin_req)
            .await
            .unwrap_err();
        assert!(
            matches!(err, tokio_tungstenite::tungstenite::Error::Http(resp) if resp.status().as_u16() == 403),
            "web origin must be refused with 403"
        );

        // 2. Connect mock MV3 extension with chrome-extension:// Origin.
        let mut bridge_req = format!(
            "ws://127.0.0.1:{port}/bridge/{token}?client=multicc-cdp-bridge&version=0.1.0&browser=Chrome"
        )
        .into_client_request()
        .unwrap();
        bridge_req.headers_mut().insert(
            "Origin",
            "chrome-extension://abcdefghijklmnop".parse().unwrap(),
        );
        let (bridge_ws, _) = tokio_tungstenite::connect_async(bridge_req).await.unwrap();
        let (mut ext_sink, mut ext_stream) = bridge_ws.split();

        let (detach_tx, mut detach_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let (stop_ext_tx, mut stop_ext_rx) = tokio::sync::oneshot::channel::<()>();

        let mock_ext = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut stop_ext_rx => {
                        let _ = ext_sink.close().await;
                        break;
                    }
                    msg = ext_stream.next() => {
                        let Some(Ok(Message::Text(text))) = msg else { break };
                        let req: Value = serde_json::from_str(&text).unwrap();
                        let id = req["id"].as_i64().unwrap();
                        let method = req["method"].as_str().unwrap_or("");
                        let session_id = req["sessionId"].as_str();
                        let params = &req["params"];

                        let reply = match (session_id, method) {
                            (None, "Target.setDiscoverTargets") => {
                                json!({ "id": id, "result": {} })
                            }
                            (None, "Target.attachToBrowserTarget") => {
                                json!({
                                    "id": id,
                                    "error": { "code": -32601, "message": "not supported by extension bridge" }
                                })
                            }
                            (None, "Target.getTargets") => {
                                json!({
                                    "id": id,
                                    "result": {
                                        "targetInfos": [{
                                            "targetId": "tab-42",
                                            "type": "page",
                                            "title": "Example",
                                            "url": "https://example.com"
                                        }]
                                    }
                                })
                            }
                            (None, "Target.attachToTarget") => {
                                assert_eq!(params["targetId"], "tab-42");
                                json!({ "id": id, "result": { "sessionId": "ext-42-1" } })
                            }
                            (None, "Target.detachFromTarget") => {
                                if let Some(sid) = params["sessionId"].as_str() {
                                    let _ = detach_tx.send(sid.to_string());
                                }
                                json!({ "id": id, "result": {} })
                            }
                            (Some("ext-42-1"), "Page.navigate") => {
                                assert_eq!(params["url"], "https://multicc.dev");
                                let nav_reply = json!({
                                    "id": id,
                                    "sessionId": "ext-42-1",
                                    "result": { "frameId": "frame-1" }
                                });
                                ext_sink.send(Message::Text(nav_reply.to_string().into())).await.unwrap();
                                // Also push a session-scoped CDP event
                                let evt = json!({
                                    "sessionId": "ext-42-1",
                                    "method": "Page.loadEventFired",
                                    "params": { "timestamp": 123.45 }
                                });
                                ext_sink.send(Message::Text(evt.to_string().into())).await.unwrap();
                                continue;
                            }
                            _ => json!({ "id": id, "result": {} }),
                        };
                        ext_sink.send(Message::Text(reply.to_string().into())).await.unwrap();
                    }
                }
            }
        });

        // Wait briefly for server to register bridge
        for _ in 0..40 {
            if daemon.pool.bridge_connected() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let status = daemon.status().await;
        assert_eq!(status["bridgeConnected"], true);
        assert_eq!(status["bridgeClientInfo"]["extensionId"], "abcdefghijklmnop");
        assert_eq!(status["bridgeClientInfo"]["version"], "0.1.0");
        assert_eq!(
            status["bridgeEndpoint"],
            format!("ws://127.0.0.1:{port}/bridge/{token}")
        );

        // 3. Connect CDP client to /cdp/<token>?activePort=extension&lane=test&ttl=0
        let cdp_url = format!("ws://127.0.0.1:{port}/cdp/{token}?activePort=extension&lane=test&ttl=0");
        let (mut client_ws, _) = tokio_tungstenite::connect_async(&cdp_url).await.unwrap();

        // Target.getTargets
        client_ws
            .send(Message::Text(
                json!({ "id": 10, "method": "Target.getTargets", "params": {} })
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
        let msg = timeout(Duration::from_secs(3), client_ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let resp: Value = serde_json::from_str(&msg.into_text().unwrap()).unwrap();
        assert_eq!(resp["id"], 10);
        assert_eq!(resp["result"]["targetInfos"][0]["targetId"], "tab-42");

        // Target.attachToTarget
        client_ws
            .send(Message::Text(
                json!({
                    "id": 11,
                    "method": "Target.attachToTarget",
                    "params": { "targetId": "tab-42", "flatten": true }
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();
        let msg = timeout(Duration::from_secs(3), client_ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let resp: Value = serde_json::from_str(&msg.into_text().unwrap()).unwrap();
        assert_eq!(resp["id"], 11);
        assert_eq!(resp["result"]["sessionId"], "ext-42-1");

        // Page.navigate (session-scoped) -> response + pushed Page.loadEventFired event
        client_ws
            .send(Message::Text(
                json!({
                    "id": 12,
                    "sessionId": "ext-42-1",
                    "method": "Page.navigate",
                    "params": { "url": "https://multicc.dev" }
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();
        let msg1 = timeout(Duration::from_secs(3), client_ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let nav_resp: Value = serde_json::from_str(&msg1.into_text().unwrap()).unwrap();
        assert_eq!(nav_resp["id"], 12);
        assert_eq!(nav_resp["result"]["frameId"], "frame-1");

        let msg2 = timeout(Duration::from_secs(3), client_ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let evt: Value = serde_json::from_str(&msg2.into_text().unwrap()).unwrap();
        assert_eq!(evt["sessionId"], "ext-42-1");
        assert_eq!(evt["method"], "Page.loadEventFired");
        assert_eq!(evt["params"]["timestamp"], 123.45);

        // 4. Disconnect CDP client -> lane (ttl=0) closes and detaches ext-42-1 cleanly!
        client_ws.close(None).await.unwrap();
        let detached = timeout(Duration::from_secs(3), detach_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(detached, "ext-42-1");

        // 5. Disconnect mock extension -> bridgeConnected becomes false, zero leaked upstreams!
        let _ = stop_ext_tx.send(());
        let _ = mock_ext.await;
        for _ in 0..40 {
            if !daemon.pool.bridge_connected() && daemon.pool.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let status_after = daemon.status().await;
        assert_eq!(status_after["bridgeConnected"], false);
        assert!(status_after["bridgeClientInfo"].is_null());
        assert!(daemon.pool.is_empty());

        server_task.abort();
    }

    #[tokio::test]
    async fn extension_bridge_replacement_closes_old_and_keeps_new_live() {
        use serde_json::{json, Value};
        use tokio::time::{timeout, Duration};

        let dir = std::env::temp_dir().join(format!(
            "multicc-cdpd-bridge-replace-{}",
            std::process::id()
        ));
        let paths = crate::paths::Paths {
            socket: dir.join("cdp.sock"),
            lock: dir.join("cdpd.lock"),
            log: dir.join("cdpd.log"),
            endpoint: dir.join("endpoint.json"),
            dir,
        };
        let daemon = Daemon::new(paths);
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let token = "replacebridgetoken0123456789abcd".to_string();
        let _ = daemon.front.set(FrontInfo {
            port,
            token: token.clone(),
        });
        let server_task = tokio::spawn(serve(listener, daemon.clone()));

        // First extension connects
        let url1 = format!("ws://127.0.0.1:{port}/bridge/{token}?version=1.0.0");
        let (ws1, _) = tokio_tungstenite::connect_async(&url1).await.unwrap();
        for _ in 0..40 {
            if daemon.pool.bridge_connected() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            daemon.pool.bridge_client_info().unwrap().version.as_deref(),
            Some("1.0.0")
        );

        // Second extension connects before first closes -> replaces atomically
        let url2 = format!("ws://127.0.0.1:{port}/bridge/{token}?version=2.0.0");
        let (ws2, _) = tokio_tungstenite::connect_async(&url2).await.unwrap();
        let (mut ext2_sink, mut ext2_stream) = ws2.split();
        let ext2_task = tokio::spawn(async move {
            while let Some(Ok(Message::Text(text))) = ext2_stream.next().await {
                let req: Value = serde_json::from_str(&text).unwrap();
                let id = req["id"].as_i64().unwrap();
                let method = req["method"].as_str().unwrap_or("");
                let reply = match method {
                    "Target.attachToBrowserTarget" => {
                        json!({ "id": id, "error": { "code": -32601, "message": "unsupported" } })
                    }
                    "Browser.getVersion" => {
                        json!({ "id": id, "result": { "product": "Chrome/146-ext-v2" } })
                    }
                    _ => json!({ "id": id, "result": {} }),
                };
                if ext2_sink
                    .send(Message::Text(reply.to_string().into()))
                    .await
                    .is_err()
                {
                    break;
                }
            }
        });

        for _ in 0..40 {
            if daemon
                .pool
                .bridge_client_info()
                .and_then(|i| i.version)
                .as_deref()
                == Some("2.0.0")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // Drop first socket after replacement; generation guard ensures second stays registered!
        drop(ws1);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(daemon.pool.bridge_connected());
        assert_eq!(
            daemon.pool.bridge_client_info().unwrap().version.as_deref(),
            Some("2.0.0")
        );

        // CDP client routes to second extension
        let cdp_url = format!("ws://127.0.0.1:{port}/cdp/{token}?activePort=extension");
        let (mut client_ws, _) = tokio_tungstenite::connect_async(&cdp_url).await.unwrap();
        client_ws
            .send(Message::Text(
                json!({ "id": 1, "method": "Browser.getVersion" })
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
        let msg = timeout(Duration::from_secs(3), client_ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let resp: Value = serde_json::from_str(&msg.into_text().unwrap()).unwrap();
        assert_eq!(resp["result"]["product"], "Chrome/146-ext-v2");

        ext2_task.abort();
        server_task.abort();
    }
}

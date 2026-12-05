//! Interactive terminal WebSocket (`WS /?id=<sessionId>`).
//!
//! Attaches clients to the Rust `TerminalManager` (direct PTY or tmux-backed),
//! streaming backlog + live output and forwarding `input`, `resize`, and `stop`
//! JSON control frames matching `public/client.js`.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, Response, Uri};
use futures_util::{SinkExt, StreamExt};
use hyper_util::rt::TokioIo;
use multicc_core::auth_runtime::Request as AuthRequest;
use serde_json::{json, Value};
use tokio::sync::broadcast::error::RecvError;
use tokio_tungstenite::tungstenite::protocol::Role;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

use crate::app::express::{self, RequestCtx};
use crate::app::{session_routes, App};
use crate::terminal::{is_tmux_detach_exit, TerminalHandle, TerminalSize};
use crate::ws_chat;
use crate::ws_machines::close_frame;

pub fn claims(uri: &Uri) -> bool {
    if uri.path() != "/" {
        return false;
    }
    let Some(query) = uri.query() else {
        return false;
    };
    url::form_urlencoded::parse(query.as_bytes())
        .any(|(k, v)| (k == "id" && !v.trim().is_empty()) || (k == "_" && !v.trim().is_empty()))
}

fn query_param(uri: &Uri, name: &str) -> Option<String> {
    let query = uri.query()?;
    url::form_urlencoded::parse(query.as_bytes())
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.into_owned())
        .filter(|v| !v.trim().is_empty())
}

async fn authorize_http(app: &App, ctx: &RequestCtx, peer: SocketAddr) -> Option<Response<Body>> {
    if !app.auth.has_local() {
        return Some(express::json(
            ctx,
            503,
            &json!({"error": "authentication runtime unavailable", "code": "AUTH_UNAVAILABLE"}),
            &[],
        ));
    }
    let snapshot = match app.auth.snapshot().await {
        Ok(snapshot) => snapshot,
        Err(_) => {
            return Some(express::json(
                ctx,
                503,
                &json!({"error": "authentication runtime unavailable", "code": "AUTH_UNAVAILABLE"}),
                &[],
            ));
        }
    };
    if snapshot.shutting_down {
        return Some(express::json(
            ctx,
            503,
            &json!({"error": "server is shutting down", "code": "SERVER_SHUTTING_DOWN"}),
            &[("Retry-After", "1")],
        ));
    }
    app.gate(ctx, &peer.ip().to_string(), &snapshot).await
}

pub async fn handle_ws(
    app: Arc<App>,
    peer: SocketAddr,
    mut request: Request<Body>,
) -> Response<Body> {
    let mut authorized = false;
    if let Some(ticket) = query_param(request.uri(), "ticket") {
        if app.auth.has_local() {
            let reply = app
                .auth
                .request(AuthRequest::ConsumeTicket {
                    ticket,
                    path: request.uri().path().to_owned(),
                })
                .await;
            if matches!(
                reply,
                Ok(multicc_core::auth_runtime::Response::Redeemed { .. })
            ) {
                authorized = true;
            }
        }
    }
    if !authorized {
        let (parts, body) = request.into_parts();
        let ctx = RequestCtx::new(&parts);
        if let Some(refusal) = authorize_http(&app, &ctx, peer).await {
            return refusal;
        }
        request = Request::from_parts(parts, body);
    }

    let Some(session_id) = query_param(request.uri(), "id") else {
        let (parts, _body) = request.into_parts();
        let ctx = RequestCtx::new(&parts);
        return express::json(
            &ctx,
            400,
            &json!({"error": "terminal session id is required"}),
            &[],
        );
    };

    let (handle, cli) = match session_routes::attach_or_start_terminal(&app, &session_id).await {
        Ok(pair) => pair,
        Err(error) => {
            let (parts, _body) = request.into_parts();
            let ctx = RequestCtx::new(&parts);
            let status = if error.contains("not found")
                || error.contains("Not found")
                || error.contains("404")
            {
                404
            } else if error.contains("not a terminal") || error.contains("400") {
                400
            } else {
                500
            };
            return express::json(&ctx, status, &json!({"error": error}), &[]);
        }
    };

    let builder = match ws_chat::respond(&request) {
        Ok(builder) => builder,
        Err(response) => return *response,
    };

    let upgrade = hyper::upgrade::on(&mut request);
    tokio::spawn(async move {
        let Ok(io) = upgrade.await else { return };
        let _connected = app.ws_clients.enter();
        let ws = WebSocketStream::from_raw_socket(TokioIo::new(io), Role::Server, None).await;
        serve_terminal(app, session_id, cli, handle, ws).await;
    });

    builder.body(Body::empty()).expect("valid 101 response")
}

async fn serve_terminal<S>(
    app: Arc<App>,
    session_id: String,
    cli: String,
    handle: TerminalHandle,
    ws: WebSocketStream<S>,
) where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (mut sink, mut stream) = ws.split();

    let hello = json!({
        "type": "session_id",
        "id": session_id,
        "cli": cli,
    })
    .to_string();
    if sink.send(Message::Text(hello.into())).await.is_err() {
        return;
    }

    let mut sub = handle.subscribe();
    if !sub.backlog.is_empty() {
        let snap = json!({
            "type": "snapshot",
            "data": String::from_utf8_lossy(&sub.backlog),
        })
        .to_string();
        if sink.send(Message::Text(snap.into())).await.is_err() {
            return;
        }
    }

    let exit_fut = handle.wait();
    tokio::pin!(exit_fut);

    loop {
        tokio::select! {
            biased;
            chunk = sub.receiver.recv() => {
                match chunk {
                    Ok(bytes) => {
                        let frame = json!({
                            "type": "output",
                            "data": String::from_utf8_lossy(&bytes),
                        })
                        .to_string();
                        if sink.send(Message::Text(frame.into())).await.is_err() {
                            break;
                        }
                    }
                    Err(RecvError::Lagged(_)) => {
                        sub = handle.subscribe();
                        let snap = json!({
                            "type": "snapshot",
                            "data": String::from_utf8_lossy(&sub.backlog),
                        })
                        .to_string();
                        if sink.send(Message::Text(snap.into())).await.is_err() {
                            break;
                        }
                    }
                    Err(RecvError::Closed) => {
                        let exit = (&mut exit_fut).await;
                        if !is_tmux_detach_exit(&exit) {
                            let frame = json!({
                                "type": "exit",
                                "code": exit.code,
                                "signal": exit.signal,
                                "data": "",
                            })
                            .to_string();
                            let _ = sink.send(Message::Text(frame.into())).await;
                        }
                        let _ = sink.send(close_frame(1000, "")).await;
                        break;
                    }
                }
            }
            exit = &mut exit_fut => {
                if !is_tmux_detach_exit(&exit) {
                    let frame = json!({
                        "type": "exit",
                        "code": exit.code,
                        "signal": exit.signal,
                        "data": "",
                    })
                    .to_string();
                    let _ = sink.send(Message::Text(frame.into())).await;
                }
                let _ = sink.send(close_frame(1000, "")).await;
                break;
            }
            incoming = stream.next() => {
                let Some(Ok(msg)) = incoming else { break };
                match msg {
                    Message::Text(text) => {
                        let Ok(val) = serde_json::from_str::<Value>(&text) else {
                            continue;
                        };
                        match val["type"].as_str() {
                            Some("input") => {
                                if let Some(data) = val["data"].as_str() {
                                    let _ = handle.write(data.as_bytes()).await;
                                }
                            }
                            Some("resize") => {
                                let cols = val["cols"].as_u64().and_then(|n| u16::try_from(n).ok());
                                let rows = val["rows"].as_u64().and_then(|n| u16::try_from(n).ok());
                                if let (Some(cols), Some(rows)) = (cols, rows) {
                                    let _ = handle.resize(TerminalSize { cols, rows }).await;
                                }
                            }
                            Some("stop") => {
                                let _ = app.terminals.stop(&session_id).await;
                            }
                            _ => {}
                        }
                    }
                    Message::Ping(payload) => {
                        let _ = sink.send(Message::Pong(payload)).await;
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
        }
    }
}

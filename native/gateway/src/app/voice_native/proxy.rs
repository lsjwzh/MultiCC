//! Reverse proxy for `/voice-gateway/web` (both HTTP and WebSocket Upgrade)
//! to the local `qwen-audio-agent` child listening on `127.0.0.1:<port>`.
//!
//! Mirrors the retired `src/routes/voice-gateway-proxy.js`:
//! * Strips `/voice-gateway/web` prefix before forwarding (`/voice-gateway/web/?x=1` → `/?x=1`)
//! * Rewrites `Host` to `127.0.0.1:<port>` and strips `Origin`/`Referer` so the
//!   child's `enforceSameOrigin` treats the proxied request as a local browser.
//! * Answers `503 {"ok":false,"error":"voice_gateway_not_running"}` when the
//!   child is not running, and `502 {"ok":false,"error":"voice_proxy_unreachable"}`
//!   if the loopback connection fails.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::Body;
use axum::http::header::{HeaderName, HeaderValue};
use axum::http::{Request, Response, StatusCode};
use http_body_util::BodyExt;
use hyper_util::rt::TokioIo;
use multicc_core::voice_runtime_routes::PROXY_PREFIX;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::app::express::{self, RequestCtx};
use crate::app::App;

pub fn claims(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower == PROXY_PREFIX || lower.starts_with(&format!("{PROXY_PREFIX}/"))
}

fn strip_prefix(path_and_query: &str) -> String {
    let rest = if path_and_query.len() >= PROXY_PREFIX.len() {
        &path_and_query[PROXY_PREFIX.len()..]
    } else {
        ""
    };
    if rest.is_empty() {
        "/".to_string()
    } else if rest.starts_with('/') {
        rest.to_string()
    } else {
        format!("/{rest}")
    }
}

fn is_upgrade_request(headers: &axum::http::HeaderMap) -> bool {
    let has_upgrade_conn = headers
        .get("connection")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.split(',')
                .any(|p| p.trim().eq_ignore_ascii_case("upgrade"))
        });
    let has_ws = headers
        .get("upgrade")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("websocket"));
    has_upgrade_conn && has_ws
}

pub async fn handle(app: Arc<App>, request: Request<Body>, peer: SocketAddr) -> Response<Body> {
    let (parts, body) = request.into_parts();
    let ctx = RequestCtx::new(&parts);

    // Enforce normal MultiCC auth gate (allows loopback, cookie, bearer, ?token=).
    if app.auth.has_local() {
        if let Ok(snapshot) = app.auth.snapshot().await {
            if snapshot.shutting_down {
                return express::json(
                    &ctx,
                    503,
                    &json!({"ok": false, "error": "server_shutting_down"}),
                    &[("Retry-After", "1")],
                );
            }
            if let Some(refusal) = app.gate(&ctx, &peer.ip().to_string(), &snapshot).await {
                return refusal;
            }
        }
    }

    let Some(port) = app.voice_native.active_global_port().await else {
        return express::json(
            &ctx,
            503,
            &json!({"ok": false, "error": "voice_gateway_not_running"}),
            &[],
        );
    };

    let target_pq = strip_prefix(
        parts
            .uri
            .path_and_query()
            .map(|pq| pq.as_str())
            .unwrap_or("/"),
    );

    if is_upgrade_request(&parts.headers) {
        let req = Request::from_parts(parts, body);
        return handle_ws_proxy(port, &target_pq, req).await;
    }

    handle_http_proxy(&ctx, port, &target_pq, parts, body).await
}

async fn handle_http_proxy(
    ctx: &RequestCtx,
    port: u16,
    target_pq: &str,
    parts: axum::http::request::Parts,
    body: Body,
) -> Response<Body> {
    let stream = match TcpStream::connect(("127.0.0.1", port)).await {
        Ok(s) => s,
        Err(_) => {
            return express::json(
                ctx,
                502,
                &json!({"ok": false, "error": "voice_proxy_unreachable"}),
                &[],
            );
        }
    };
    let _ = stream.set_nodelay(true);
    let io = TokioIo::new(stream);
    let (mut sender, conn) = match hyper::client::conn::http1::handshake(io).await {
        Ok(pair) => pair,
        Err(_) => {
            return express::json(
                ctx,
                502,
                &json!({"ok": false, "error": "voice_proxy_unreachable"}),
                &[],
            );
        }
    };
    tokio::spawn(async move {
        let _ = conn.await;
    });

    let mut req_builder = hyper::Request::builder()
        .method(parts.method.clone())
        .uri(target_pq);
    for (name, value) in &parts.headers {
        let lower = name.as_str();
        if lower.eq_ignore_ascii_case("host")
            || lower.eq_ignore_ascii_case("origin")
            || lower.eq_ignore_ascii_case("referer")
        {
            continue;
        }
        req_builder = req_builder.header(name, value);
    }
    req_builder = req_builder.header("host", format!("127.0.0.1:{port}"));
    let upstream_req = match req_builder.body(body) {
        Ok(req) => req,
        Err(_) => {
            return express::json(
                ctx,
                502,
                &json!({"ok": false, "error": "voice_proxy_unreachable"}),
                &[],
            );
        }
    };

    let upstream_res = match sender.send_request(upstream_req).await {
        Ok(res) => res,
        Err(_) => {
            return express::json(
                ctx,
                502,
                &json!({"ok": false, "error": "voice_proxy_unreachable"}),
                &[],
            );
        }
    };

    let (res_parts, res_body) = upstream_res.into_parts();
    let mut builder = Response::builder().status(res_parts.status);
    for (name, value) in &res_parts.headers {
        builder = builder.header(name, value);
    }
    builder
        .body(Body::new(res_body.map_err(axum::Error::new)))
        .unwrap_or_else(|_| {
            express::json(
                ctx,
                502,
                &json!({"ok": false, "error": "voice_proxy_unreachable"}),
                &[],
            )
        })
}

async fn handle_ws_proxy(port: u16, target_pq: &str, mut request: Request<Body>) -> Response<Body> {
    let mut upstream = match TcpStream::connect(("127.0.0.1", port)).await {
        Ok(s) => s,
        Err(_) => {
            return Response::builder()
                .status(StatusCode::BAD_GATEWAY)
                .header("Content-Type", "application/json")
                .body(Body::from(
                    r#"{"ok":false,"error":"voice_proxy_unreachable"}"#,
                ))
                .unwrap();
        }
    };
    let _ = upstream.set_nodelay(true);

    // Build raw HTTP/1.1 upgrade request to the loopback child.
    let mut raw_req = format!("GET {target_pq} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n");
    for (name, value) in request.headers() {
        let lower = name.as_str();
        if lower.eq_ignore_ascii_case("host")
            || lower.eq_ignore_ascii_case("origin")
            || lower.eq_ignore_ascii_case("referer")
        {
            continue;
        }
        if let Ok(v) = value.to_str() {
            raw_req.push_str(name.as_str());
            raw_req.push_str(": ");
            raw_req.push_str(v);
            raw_req.push_str("\r\n");
        }
    }
    raw_req.push_str("\r\n");
    if upstream.write_all(raw_req.as_bytes()).await.is_err() {
        return Response::builder()
            .status(StatusCode::BAD_GATEWAY)
            .body(Body::empty())
            .unwrap();
    }

    // Read upstream HTTP response head up to `\r\n\r\n`.
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 1024];
    let head_end = loop {
        match upstream.read(&mut chunk).await {
            Ok(0) | Err(_) => {
                return Response::builder()
                    .status(StatusCode::BAD_GATEWAY)
                    .body(Body::empty())
                    .unwrap();
            }
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break pos + 4;
                }
                if buf.len() > 32 * 1024 {
                    return Response::builder()
                        .status(StatusCode::BAD_GATEWAY)
                        .body(Body::empty())
                        .unwrap();
                }
            }
        }
    };

    let head_text = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let leftover = buf[head_end..].to_vec();
    let mut lines = head_text.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(502);

    let mut resp_builder = Response::builder().status(status_code);
    for line in lines {
        if line.is_empty() {
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            if let (Ok(name), Ok(val)) = (
                HeaderName::from_bytes(k.trim().as_bytes()),
                HeaderValue::from_str(v.trim()),
            ) {
                resp_builder = resp_builder.header(name, val);
            }
        }
    }

    if status_code != 101 {
        return resp_builder.body(Body::from(leftover)).unwrap();
    }

    let on_upgrade = hyper::upgrade::on(&mut request);
    tokio::spawn(async move {
        let Ok(upgraded) = on_upgrade.await else {
            return;
        };
        let mut client = TokioIo::new(upgraded);
        if !leftover.is_empty() && client.write_all(&leftover).await.is_err() {
            return;
        }
        let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
    });

    resp_builder.body(Body::empty()).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claims_and_strips_prefix() {
        assert!(claims("/voice-gateway/web"));
        assert!(claims("/voice-gateway/web/"));
        assert!(claims("/voice-gateway/web/api/realtime"));
        assert!(!claims("/voice-gateway/other"));
        assert_eq!(strip_prefix("/voice-gateway/web"), "/");
        assert_eq!(strip_prefix("/voice-gateway/web/"), "/");
        assert_eq!(
            strip_prefix("/voice-gateway/web/?session=abc"),
            "/?session=abc"
        );
        assert_eq!(strip_prefix("/voice-gateway/web/api/health"), "/api/health");
    }
}

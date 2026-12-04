//! The production WebSocket upgrade for chat and Aux. App owns the Rust
//! runtime used by every admitted socket.
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::{
    body::Body,
    http::{response::Builder, Request, Response, StatusCode, Uri},
};
use hyper_util::rt::TokioIo;
use tokio_tungstenite::{
    tungstenite::protocol::{Role, WebSocketConfig},
    WebSocketStream,
};

use crate::{app::App, ws_chat_native, ws_handshake};

pub const PATH: &str = "/ws/chat";
pub(crate) const AUX_PATH: &str = "/ws/aux";
pub(crate) const AIR_PATH: &str = "/ws/meta";

/// `ws`'s default `maxPayload`, which the retired Node server ran with.
const MAX_PAYLOAD: usize = 100 * 1024 * 1024;

pub fn heartbeat_interval() -> tokio::time::Interval {
    let period = Duration::from_secs(30);
    let mut timer = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    timer
}

pub fn claims(path: &str) -> bool {
    matches!(path, PATH | AUX_PATH)
}

pub(crate) fn claims_air(uri: &Uri) -> bool {
    uri.path() == AIR_PATH
        && uri.query().is_some_and(|query| {
            url::form_urlencoded::parse(query.as_bytes())
                .find(|(key, _)| key == "air")
                .is_some_and(|(_, value)| value == "1")
        })
}

pub(crate) fn config() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_frame_size(Some(MAX_PAYLOAD))
        .max_message_size(Some(MAX_PAYLOAD))
}

/// Plans the handshake for `request` and turns the plan into an HTTP response:
/// `Ok(builder)` carries the 101 headers (the caller sets the status and body
/// and returns it after taking the upgrade), `Err(response)` is the refusal
/// the `ws` server would have written. The planner itself stays free of HTTP
/// types so its frozen corpus can be checked, and mutated, on its own.
pub(crate) fn respond(request: &Request<Body>) -> Result<Builder, Box<Response<Body>>> {
    let header = |name| {
        request
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
    };
    let plan = ws_handshake::plan(&ws_handshake::Request {
        method: request.method().as_str(),
        upgrade: header("upgrade"),
        key: header("sec-websocket-key"),
        version: header("sec-websocket-version"),
        protocol: header("sec-websocket-protocol"),
    });
    let raw = String::from_utf8(plan.response).expect("handshake is ASCII");
    let (head, body) = raw.split_once("\r\n\r\n").expect("complete handshake");
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|value| value.parse::<u16>().ok())
        .expect("handshake status");
    let mut builder = Response::builder().status(status);
    for line in lines {
        let (name, value) = line.split_once(": ").expect("handshake header");
        builder = builder.header(name, value);
    }
    if plan.accepted {
        Ok(builder)
    } else {
        Err(Box::new(
            builder
                .body(Body::from(body.to_owned()))
                .expect("handshake response"),
        ))
    }
}

pub async fn handle(
    app: Arc<App>,
    peer: SocketAddr,
    _local: SocketAddr,
    mut request: Request<Body>,
) -> Response<Body> {
    let builder = match respond(&request) {
        Ok(builder) => builder,
        Err(refusal) => return *refusal,
    };
    let connection = ws_chat_native::ConnectionRequest::new(&request, peer.ip());
    let upgrade = hyper::upgrade::on(&mut request);
    tokio::spawn(async move {
        let Ok(upgraded) = upgrade.await else { return };
        let _connected = app.ws_clients.enter();
        let socket =
            WebSocketStream::from_raw_socket(TokioIo::new(upgraded), Role::Server, Some(config()))
                .await;
        ws_chat_native::serve(app, connection, socket).await;
    });
    builder
        .status(StatusCode::SWITCHING_PROTOCOLS)
        .body(Body::empty())
        .expect("handshake response")
}

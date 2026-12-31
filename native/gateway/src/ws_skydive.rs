use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, Response};
use serde_json::json;

use crate::app::express::RequestCtx;
use crate::app::App;

pub const PATH: &str = "/ws/skydive";

pub fn claims(path: &str) -> bool {
    path.strip_suffix('/')
        .unwrap_or(path)
        .eq_ignore_ascii_case(PATH)
}

pub async fn handle(app: Arc<App>, peer: SocketAddr, request: Request<Body>) -> Response<Body> {
    let (parts, body) = request.into_parts();
    let ctx = RequestCtx::new(&parts);
    let Some(snapshot) = app.auth.snapshot().await.ok() else {
        return crate::app::auth_runtime_unavailable();
    };
    if let Some(response) = app.gate(&ctx, &peer.ip().to_string(), &snapshot).await {
        return response;
    }
    crate::skydive::session::handle_ws(
        app.clone(),
        app.skydive.clone(),
        Request::from_parts(parts, body),
    )
    .await
}

pub fn unavailable() -> serde_json::Value {
    json!({"ok":false,"error":"skydive_unavailable"})
}

//! Rust front door for cross-machine `dispatch_master` / `route_task` /
//! `dispatch_slave` control endpoints and real-time SSE receipt pushing.
//!
//! Public endpoints (authenticated strictly by `x-multicc-machine-grant`):
//! - `GET  /api/cross-machine/targets`
//! - `POST /api/cross-machine/dispatches`
//! - `GET  /api/cross-machine/dispatches/:opId`
//! - `POST /api/cross-machine/dispatches/:opId/cancel`
//! - `POST /api/cross-machine/receipts/ack`
//! - `GET  /api/cross-machine/receipts/stream` (native Rust SSE with catch-up replay)
//! - `GET  /api/cross-machine/session-queue/:sid` (read one session's FIFO queue state)
//! - `POST /api/cross-machine/session-queue/:sid/action` (`insert_queued`/`resolve`/`resume`/… queue rescue)
//!
//! Internal loopback push (local-only + active `auth_control` capability):
//! - `POST /api/__gateway/cross-machine/event`

use std::convert::Infallible;
use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::{Method, Response, StatusCode};
use futures_util::stream;
pub use multicc_core::cross_machine_dispatch::Route;
use multicc_core::cross_machine_dispatch::{
    self as core, format_sse, operation_id_in, validate_ack_body, validate_admit_body,
    CrossMachineEvent, SSE_HEARTBEAT_INTERVAL,
};
use multicc_core::http_gate;
use multicc_core::machines::{self, AuthorizedGrant};
use serde_json::{json, Value};
use tokio::sync::{broadcast, mpsc};

use crate::app::express::{self, RequestCtx};
use crate::app::{options, App};

mod native;
mod outgoing;
mod recover_backoff;
mod router;
pub(crate) use native::{remote_progress, RemoteProgress};
pub(crate) use outgoing::{
    cancel_remote, dispatch_remote, list_machines, recover_remote, status_remote,
};
pub(crate) use router::router;

const MAX_BODY_BYTES: usize = 512 * 1024;

pub fn claim(method: &Method, path: &str) -> Option<Route> {
    core::claim(method.as_str(), path)
}

pub fn options_share(path: &str) -> Option<String> {
    core::options_share(path)
}

fn host_unavailable(ctx: &RequestCtx) -> Response<Body> {
    express::json(
        ctx,
        503,
        &json!({
            "ok": false,
            "code": "rust_backend_unavailable",
            "error": "跨机编排接口尚未就绪，请检查目标电脑 MultiCC 主服务是否运行中",
        }),
        &[],
    )
}

async fn require_grant(
    app: &App,
    ctx: &RequestCtx,
) -> Result<AuthorizedGrant, Box<Response<Body>>> {
    let credential = ctx
        .headers
        .get("x-multicc-machine-grant")
        .unwrap_or("")
        .to_owned();
    let root = app.data_root.to_string_lossy().into_owned();
    let (method, path) = (ctx.method.to_string(), ctx.original_url.clone());
    tokio::task::spawn_blocking(move || {
        machines::authorize_grant(&root, &credential, &method, &path)
    })
    .await
    .ok()
    .flatten()
    .ok_or_else(|| {
        Box::new(express::json(
            ctx,
            403,
            &json!({
                "ok": false,
                "code": "machine_grant_required",
                "error": "跨机派发接口仅允许已配对电脑凭有效的 x-multicc-machine-grant 访问",
            }),
            &[],
        ))
    })
}

async fn read_json_body(ctx: &RequestCtx, body: Body) -> Result<Value, Box<Response<Body>>> {
    let bytes = to_bytes(body, MAX_BODY_BYTES).await.map_err(|_| {
        Box::new(express::json(
            ctx,
            413,
            &json!({
                "ok": false,
                "code": "payload_too_large",
                "error": "请求体超过大小限制",
            }),
            &[],
        ))
    })?;
    if bytes.is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_slice(&bytes).map_err(|_| {
        Box::new(express::json(
            ctx,
            400,
            &json!({
                "ok": false,
                "code": "invalid_json",
                "error": "请求体不是合法 JSON",
            }),
            &[],
        ))
    })
}

async fn dispatch_call(
    app: &Arc<App>,
    ctx: &RequestCtx,
    grant: &AuthorizedGrant,
    payload: Value,
) -> Response<Body> {
    let (status, body) = native::handle(app, grant, payload).await;
    express::json(ctx, status, &body, &[("Cache-Control", "no-store")])
}

/// Internal loopback push from the slave Node/addon process into the gateway
/// SSE broadcast hub. Does not require an auth snapshot round-trip.
pub async fn handle_internal_event(
    app: &Arc<App>,
    ctx: &RequestCtx,
    body: Body,
    peer: &str,
) -> Response<Body> {
    if !http_gate::is_local_request(peer, &ctx.headers) {
        return express::json(
            ctx,
            403,
            &json!({ "ok": false, "code": "local_only", "error": "loopback only" }),
            &[],
        );
    }
    let cap = ctx
        .headers
        .get("x-multicc-gateway-capability")
        .unwrap_or("");
    if !app.auth.verify_capability(cap) {
        return express::json(
            ctx,
            403,
            &json!({ "ok": false, "code": "invalid_capability", "error": "forbidden" }),
            &[],
        );
    }
    let bytes = match to_bytes(body, MAX_BODY_BYTES).await {
        Ok(b) => b,
        Err(_) => {
            return express::json(
                ctx,
                413,
                &json!({ "ok": false, "code": "payload_too_large", "error": "event too large" }),
                &[],
            );
        }
    };
    let Ok(event) = serde_json::from_slice::<CrossMachineEvent>(&bytes) else {
        return express::json(
            ctx,
            400,
            &json!({ "ok": false, "code": "invalid_event", "error": "invalid cross-machine event" }),
            &[],
        );
    };
    if event.master_machine_id.trim().is_empty() || event.event.trim().is_empty() {
        return express::json(
            ctx,
            400,
            &json!({ "ok": false, "code": "invalid_event", "error": "masterMachineId and event are required" }),
            &[],
        );
    }
    let receivers = app.cross_machine_hub.publish(event);
    express::json(
        ctx,
        200,
        &json!({ "ok": true, "receivers": receivers }),
        &[],
    )
}

pub async fn handle(
    app: &Arc<App>,
    route: Route,
    ctx: &RequestCtx,
    body: Body,
    peer: &str,
) -> Response<Body> {
    if route == Route::Options {
        let allow = options_share(&ctx.path).unwrap_or_else(|| "GET,HEAD,POST".to_string());
        return options(ctx, &allow);
    }
    if app.lan_only && !http_gate::is_private_network_address(peer) {
        return express::json(
            ctx,
            403,
            &http_gate::public_peer_rejected_dto(&ctx.ids),
            &[],
        );
    }
    let grant = match require_grant(app, ctx).await {
        Ok(g) => g,
        Err(resp) => return *resp,
    };
    match route {
        Route::TargetsGet => {
            dispatch_call(
                app,
                ctx,
                &grant,
                json!({
                    "op": "cross-machine-targets",
                }),
            )
            .await
        }
        Route::DispatchesPost => {
            let parsed = match read_json_body(ctx, body).await {
                Ok(v) => v,
                Err(resp) => return *resp,
            };
            if let Err((status, code, msg)) = validate_admit_body(&parsed) {
                return express::json(
                    ctx,
                    status,
                    &json!({ "ok": false, "code": code, "error": msg }),
                    &[],
                );
            }
            dispatch_call(
                app,
                ctx,
                &grant,
                json!({
                    "op": "cross-machine-admit",
                    "body": parsed,
                }),
            )
            .await
        }
        Route::DispatchGet => {
            let Some(op_id) = operation_id_in(&ctx.path) else {
                return express::json(
                    ctx,
                    400,
                    &json!({ "ok": false, "code": "invalid_operation_id", "error": "非法的 operationId" }),
                    &[],
                );
            };
            dispatch_call(
                app,
                ctx,
                &grant,
                json!({
                    "op": "cross-machine-status",
                    "operationId": op_id,
                }),
            )
            .await
        }
        Route::DispatchCancelPost => {
            let Some(op_id) = operation_id_in(&ctx.path) else {
                return express::json(
                    ctx,
                    400,
                    &json!({ "ok": false, "code": "invalid_operation_id", "error": "非法的 operationId" }),
                    &[],
                );
            };
            let parsed = match read_json_body(ctx, body).await {
                Ok(v) => v,
                Err(resp) => return *resp,
            };
            dispatch_call(
                app,
                ctx,
                &grant,
                json!({
                    "op": "cross-machine-cancel",
                    "operationId": op_id,
                    "body": parsed,
                }),
            )
            .await
        }
        Route::ReceiptsAckPost => {
            let parsed = match read_json_body(ctx, body).await {
                Ok(v) => v,
                Err(resp) => return *resp,
            };
            let (op_id, settle) = match validate_ack_body(&parsed) {
                Ok(pair) => pair,
                Err((status, code, msg)) => {
                    return express::json(
                        ctx,
                        status,
                        &json!({ "ok": false, "code": code, "error": msg }),
                        &[],
                    );
                }
            };
            dispatch_call(
                app,
                ctx,
                &grant,
                json!({
                    "op": "cross-machine-ack",
                    "operationId": op_id,
                    "settle": settle,
                }),
            )
            .await
        }
        Route::SessionQueueGet => {
            let Some(sid) = core::session_id_in(&ctx.path) else {
                return express::json(
                    ctx,
                    400,
                    &json!({ "ok": false, "code": "invalid_session_id", "error": "非法的 session id" }),
                    &[],
                );
            };
            dispatch_call(
                app,
                ctx,
                &grant,
                json!({
                    "op": "cross-machine-session-queue",
                    "sessionId": sid,
                }),
            )
            .await
        }
        Route::SessionQueueActionPost => {
            let Some(sid) = core::session_id_in(&ctx.path) else {
                return express::json(
                    ctx,
                    400,
                    &json!({ "ok": false, "code": "invalid_session_id", "error": "非法的 session id" }),
                    &[],
                );
            };
            let parsed = match read_json_body(ctx, body).await {
                Ok(v) => v,
                Err(resp) => return *resp,
            };
            dispatch_call(
                app,
                ctx,
                &grant,
                json!({
                    "op": "cross-machine-session-queue-action",
                    "sessionId": sid,
                    "body": parsed,
                }),
            )
            .await
        }
        Route::ReceiptsStreamGet => handle_receipts_stream(app, ctx, grant).await,
        Route::InternalEventPost | Route::Options => unreachable!(),
    }
}

async fn handle_receipts_stream(
    app: &Arc<App>,
    ctx: &RequestCtx,
    grant: AuthorizedGrant,
) -> Response<Body> {
    let initial = match native::pending(app, &grant.owner_id).await {
        Ok(rows) => rows,
        Err(_) => return host_unavailable(ctx),
    };
    stream_native(app, grant, initial)
}

fn stream_native(app: &Arc<App>, grant: AuthorizedGrant, initial: Vec<Value>) -> Response<Body> {
    let mut live = app.cross_machine_hub.subscribe();
    let app = Arc::downgrade(app);
    let (tx, stream_rx) = mpsc::channel(64);
    tokio::spawn(async move {
        if tx.send(": connected\n\n".into()).await.is_err() {
            return;
        }
        let mut previous = std::collections::HashSet::new();
        let mut initial = Some(initial);
        let mut next_heartbeat = tokio::time::Instant::now() + SSE_HEARTBEAT_INTERVAL;
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        tick.tick().await;
        loop {
            let Some(app) = app.upgrade() else { break };
            let root = app.data_root.clone();
            let id = grant.id.clone();
            let active = tokio::task::spawn_blocking(move || {
                machines::grant_active(&root.to_string_lossy(), &id)
            })
            .await
            .unwrap_or(false);
            if !active {
                let _ = tx
                    .send(format_sse(
                        "revoked",
                        &json!({"code":"machine_grant_revoked"}),
                    ))
                    .await;
                break;
            }
            let rows = match initial.take() {
                Some(rows) => rows,
                None => match native::pending(&app, &grant.owner_id).await {
                    Ok(rows) => rows,
                    Err(_) => break,
                },
            };
            let mut current = std::collections::HashSet::new();
            for receipt in rows {
                let key = (
                    receipt["operationId"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                    receipt["settle"].as_u64().unwrap_or_default(),
                );
                if !previous.contains(&key)
                    && tx.send(format_sse("receipt", &receipt)).await.is_err()
                {
                    return;
                }
                current.insert(key);
            }
            previous = current;
            drop(app);
            if tokio::time::Instant::now() >= next_heartbeat {
                if tx.send(": heartbeat\n\n".into()).await.is_err() {
                    break;
                }
                next_heartbeat = tokio::time::Instant::now() + SSE_HEARTBEAT_INTERVAL;
            }
            loop {
                tokio::select! {
                    biased;
                    _ = tx.closed() => return,
                    _ = tick.tick() => break,
                    event = live.recv() => match event {
                        Ok(event) if event.event == "progress" && event.master_machine_id == grant.owner_id => {
                            if tx.send(format_sse("progress", &event.payload)).await.is_err() {
                                return;
                            }
                        }
                        Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                        Err(broadcast::error::RecvError::Closed) => return,
                    }
                }
            }
        }
    });
    sse_response(stream_rx)
}

fn sse_response(stream_rx: mpsc::Receiver<String>) -> Response<Body> {
    let body_stream = stream::unfold(stream_rx, |mut rx| async move {
        rx.recv()
            .await
            .map(|chunk| (Ok::<String, Infallible>(chunk), rx))
    });
    Response::builder()
        .status(StatusCode::OK)
        .header("Content-Type", "text/event-stream; charset=utf-8")
        .header("Cache-Control", "no-cache, no-store")
        .header("Connection", "keep-alive")
        .header("X-Accel-Buffering", "no")
        .body(Body::from_stream(body_stream))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

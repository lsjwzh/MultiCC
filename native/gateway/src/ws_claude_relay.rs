//! Claude Code CLI 级借道的 Host 侧 HTTP / WebSocket 路由入口（鉴权与准入）。
//! 核心路径解析与会话执行位于 `multicc_cli_relay::claude_relay_session`。

use std::net::SocketAddr;
use std::process::Stdio;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, Response, StatusCode};
use serde_json::json;
use tokio::process::Command;

use crate::app::express::{self, RequestCtx};
use crate::app::{provider_relay, App};
use crate::cli_relay_bridge::RouterMcpSpec;

pub use multicc_cli_relay::claude_relay_session::{
    claims_ping, claims_ws, handle_admitted_ws, handle_admitted_ws_with_usage, host_claude_bin,
    parse_cli_ping_provider_id, parse_cli_turn_provider_id, serve_claude_relay_session,
    CLAUDE_RELAY_BUILTIN_TOOLS,
};

/// `GET /claude-proxy/<providerId>/remote/cli-ping`
pub async fn handle_ping(app: &Arc<App>, ctx: &RequestCtx, peer: &str) -> Response<Body> {
    let Some(provider_id) = parse_cli_ping_provider_id(&ctx.path) else {
        return express::error(ctx, 404, "not found");
    };
    let headers = match provider_relay::admission_for_app(app, ctx, peer).await {
        Ok(admission) => admission.headers,
        Err(refusal) => return *refusal,
    };
    let lookup = provider_relay::provider_name(app, "claude", &provider_id).await;
    let provider_name = match lookup {
        Ok(Some(name)) => name,
        Ok(None) => {
            let mut resp = express::json(
                ctx,
                404,
                &json!({ "ok": false, "error": "Host 上对应的 Claude 线路已不存在" }),
                &[("Cache-Control", "no-store")],
            );
            provider_relay::append_headers(&mut resp, &headers);
            return resp;
        }
        Err(err) => {
            let mut resp = express::json(
                ctx,
                503,
                &json!({ "ok": false, "error": err }),
                &[("Cache-Control", "no-store")],
            );
            provider_relay::append_headers(&mut resp, &headers);
            return resp;
        }
    };
    let claude_bin = host_claude_bin();
    let claude_ok = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        Command::new(&claude_bin)
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .status(),
    )
    .await
    .is_ok_and(|res| res.is_ok_and(|s| s.success()));

    let mut resp = express::json(
        ctx,
        200,
        &json!({
            "ok": true,
            "transport": "cli-relay",
            "cli": "claude",
            "providerId": provider_id,
            "providerName": provider_name,
            "cliAvailable": claude_ok,
        }),
        &[("Cache-Control", "no-store")],
    );
    provider_relay::append_headers(&mut resp, &headers);
    resp
}

/// `WS /claude-proxy/<providerId>/remote/cli-turn`
pub async fn handle_ws(
    app: &Arc<App>,
    peer: SocketAddr,
    public_port: u16,
    router_mcp: Option<RouterMcpSpec>,
    request: Request<Body>,
) -> Response<Body> {
    let path = request.uri().path().to_string();
    let Some(provider_id) = parse_cli_turn_provider_id(&path) else {
        return Response::builder()
            .status(StatusCode::NOT_FOUND)
            .body(Body::from("not found"))
            .expect("response");
    };

    let (parts, body) = request.into_parts();
    let ctx = RequestCtx::new(&parts);
    let admission = match provider_relay::admission_for_app(app, &ctx, &peer.ip().to_string()).await
    {
        Ok(admission) => admission,
        Err(refusal) => return *refusal,
    };
    let lookup = provider_relay::provider_name(app, "claude", &provider_id).await;
    match lookup {
        Ok(Some(_)) => {}
        Ok(None) => {
            return express::json(
                &ctx,
                404,
                &json!({ "error": "Host 上对应的 Claude 线路已不存在" }),
                &[],
            );
        }
        Err(err) => {
            return express::json(&ctx, 503, &json!({ "error": err }), &[]);
        }
    }

    let usage_ctx = admission
        .share
        .map(|share| multicc_core::relay_usage::RelayUsageContext {
            data_root: app.data_root.clone(),
            share,
        });
    handle_admitted_ws_with_usage(
        Request::from_parts(parts, body),
        &admission.headers,
        provider_id,
        public_port,
        router_mcp,
        usage_ctx,
    )
}

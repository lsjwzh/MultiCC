//! 反重力（`agy`）借道分享码的 Host 侧 HTTP / WebSocket 路由入口（鉴权与准入）。
//! 核心路径解析与会话执行位于 `multicc_cli_relay::agy_relay_session`。

use std::net::SocketAddr;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, Response, StatusCode};
use serde_json::json;

use multicc_core::agy_accounts::{self as agy_store, ResolvedAgyAccount};

use crate::app::express::{self, RequestCtx};
use crate::app::{provider_relay, App};
use crate::cli_relay_bridge::RouterMcpSpec;

pub use multicc_cli_relay::agy_relay_session::{
    claims_models, claims_ping, claims_quota, claims_ws, handle_admitted_ws,
    handle_admitted_ws_with_usage, home_dir, host_agy_bin, parse_models_account_id,
    parse_ping_account_id, parse_quota_account_id, parse_turn_account_id, serve_relay_session,
    serve_relay_session_with_router,
};

/// `GET /agy-proxy/<16hex>/models[?refresh=1|true]`：供借用方透明拉取出借方对应反重力账号的实时模型目录。
///
/// 强制通过 `provider_relay::admission` 校验 `mcr1.` 凭据、撤销状态与单账号作用域；
/// 仅在 Host 本地按账号独立缓存并注入账号绑定的专用出口（fail-closed），绝不泄露凭据或原始会话信息。
pub async fn handle_models(app: &App, ctx: &RequestCtx, peer: &str) -> Response<Body> {
    let Some(account_id) = parse_models_account_id(&ctx.path) else {
        return express::error(ctx, 404, "not found");
    };
    let headers = match provider_relay::admission_for_app(app, ctx, peer).await {
        Ok(admission) => admission.headers,
        Err(refusal) => return *refusal,
    };
    let Some(home) = home_dir() else {
        let mut resp = express::json(
            ctx,
            500,
            &json!({ "error": "Host 无法定位 HOME 目录", "models": [] }),
            &[("Cache-Control", "no-store")],
        );
        provider_relay::append_headers(&mut resp, &headers);
        return resp;
    };
    let (account_home, egress_binding) = match agy_store::resolve_account(&home, Some(&account_id))
    {
        Ok(Some(ResolvedAgyAccount::Local {
            home,
            egress_binding,
        })) => (home, egress_binding),
        _ => {
            let mut resp = express::json(
                ctx,
                404,
                &json!({ "error": "Host 上对应的反重力账号已不存在", "models": [] }),
                &[("Cache-Control", "no-store")],
            );
            provider_relay::append_headers(&mut resp, &headers);
            return resp;
        }
    };
    let refresh = ctx
        .original_url
        .split('?')
        .nth(1)
        .unwrap_or("")
        .split('&')
        .any(|part| {
            part.eq_ignore_ascii_case("refresh=1") || part.eq_ignore_ascii_case("refresh=true")
        });
    let result = tokio::time::timeout(
        Duration::from_secs(25),
        crate::app::agy_catalog::query_local_account(
            &account_id,
            &account_home,
            egress_binding.as_ref(),
            refresh,
        ),
    )
    .await;
    let mut resp = match result {
        Ok(Ok((catalog, cached))) => express::json(
            ctx,
            200,
            &json!({
                "models": catalog.models,
                "current": catalog.current,
                "availableModels": catalog.concrete.map(|models| models.into_iter().map(|(model,label)|json!({ "model": model, "label": label })).collect::<Vec<_>>()),
                "source": "cli",
                "cached": cached,
            }),
            &[("Cache-Control", "no-store")],
        ),
        Ok(Err(err)) => express::json(
            ctx,
            503,
            &json!({ "error": err, "models": [] }),
            &[("Cache-Control", "no-store")],
        ),
        Err(_) => express::json(
            ctx,
            503,
            &json!({ "error": "Host 查询反重力模型目录超时", "models": [] }),
            &[("Cache-Control", "no-store")],
        ),
    };
    provider_relay::append_headers(&mut resp, &headers);
    resp
}

/// `GET /agy-proxy/<16hex>/quota[?force=1]`：供借用方透明查询出借方对应反重力账号的实时额度。
///
/// 强制通过 `provider_relay::admission` 校验 `mcr1.` 凭据、撤销状态与单账号作用域；
/// 仅在 Host 本地按账号独立缓存并注入账号绑定的专用出口（fail-closed），绝不泄露凭据或原始 CLI 输出。
pub async fn handle_quota(app: &App, ctx: &RequestCtx, peer: &str) -> Response<Body> {
    let Some(account_id) = parse_quota_account_id(&ctx.path) else {
        return express::error(ctx, 404, "not found");
    };
    let headers = match provider_relay::admission_for_app(app, ctx, peer).await {
        Ok(admission) => admission.headers,
        Err(refusal) => return *refusal,
    };
    let Some(home) = home_dir() else {
        let mut resp = express::json(
            ctx,
            500,
            &json!({ "status": "unavailable", "error": "Host 无法定位 HOME 目录" }),
            &[("Cache-Control", "no-store")],
        );
        provider_relay::append_headers(&mut resp, &headers);
        return resp;
    };
    let (account_home, egress_binding) = match agy_store::resolve_account(&home, Some(&account_id))
    {
        Ok(Some(ResolvedAgyAccount::Local {
            home,
            egress_binding,
        })) => (home, egress_binding),
        _ => {
            let mut resp = express::json(
                ctx,
                404,
                &json!({ "status": "unavailable", "error": "Host 上对应的反重力账号已不存在" }),
                &[("Cache-Control", "no-store")],
            );
            provider_relay::append_headers(&mut resp, &headers);
            return resp;
        }
    };
    let force = ctx
        .original_url
        .split('?')
        .nth(1)
        .unwrap_or("")
        .split('&')
        .any(|part| part == "force=1");
    let body = crate::app::agy_quota::query_local_account(
        &account_id,
        &account_home,
        egress_binding.as_ref(),
        force,
    )
    .await;
    let mut resp = express::json(ctx, 200, &body, &[("Cache-Control", "no-store")]);
    provider_relay::append_headers(&mut resp, &headers);
    resp
}

/// `GET /agy-proxy/<16hex>/ping`：供借用方点击「测试连通」时探测分享码有效性与 Host 账号状态。
pub async fn handle_ping(app: &App, ctx: &RequestCtx, peer: &str) -> Response<Body> {
    let Some(account_id) = parse_ping_account_id(&ctx.path) else {
        return express::error(ctx, 404, "not found");
    };
    let headers = match provider_relay::admission_for_app(app, ctx, peer).await {
        Ok(admission) => admission.headers,
        Err(refusal) => return *refusal,
    };
    let Some(home) = home_dir() else {
        return express::json(
            ctx,
            500,
            &json!({ "ok": false, "error": "Host 无法定位 HOME 目录" }),
            &[],
        );
    };
    let Some(label) = agy_store::get_local_account_label(&home, &account_id) else {
        return express::json(
            ctx,
            404,
            &json!({ "ok": false, "error": "Host 上对应的反重力账号已不存在" }),
            &[],
        );
    };
    let login = agy_store::login_status(&home, &account_id);
    let egress = agy_store::get_account_egress(&home, &account_id);
    let mut resp = express::json(
        ctx,
        200,
        &json!({
            "ok": true,
            "transport": "relay",
            "accountId": account_id,
            "label": label,
            "loggedIn": login["loggedIn"],
            "egressProfile": egress.map(|b| b.profile_id),
        }),
        &[("Cache-Control", "no-store")],
    );
    provider_relay::append_headers(&mut resp, &headers);
    resp
}

/// `WS /agy-proxy/<16hex>/turn`：认证通过后升级为 WebSocket 并执行一轮受控 `agy` 对话。
pub async fn handle_ws(
    app: &App,
    peer: SocketAddr,
    router_mcp: Option<RouterMcpSpec>,
    request: Request<Body>,
) -> Response<Body> {
    let path = request.uri().path().to_string();
    let Some(account_id) = parse_turn_account_id(&path) else {
        return Response::builder()
            .status(StatusCode::NOT_FOUND)
            .body(Body::from("not found"))
            .expect("response");
    };

    // 先做认证与作用域校验（拒绝时直接返回 HTTP 401/403，不升级 101）。
    let (parts, body) = request.into_parts();
    let ctx = RequestCtx::new(&parts);
    let admission = match provider_relay::admission_for_app(app, &ctx, &peer.ip().to_string()).await
    {
        Ok(admission) => admission,
        Err(refusal) => return *refusal,
    };
    let Some(home) = home_dir() else {
        return express::json(
            &ctx,
            500,
            &json!({ "error": "Host 无法定位 HOME 目录" }),
            &[],
        );
    };
    if agy_store::get_local_account_label(&home, &account_id).is_none() {
        return express::json(
            &ctx,
            404,
            &json!({ "error": "Host 上对应的反重力账号已不存在" }),
            &[],
        );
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
        home,
        account_id,
        router_mcp,
        usage_ctx,
    )
}

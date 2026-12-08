//! `POST /api/sessions/:id/switch-cli`.
//!
//! Ordering preserves the route stack: auth gate, then internal execution slot
//! check (`taskExecutionSlot` -> 404 before body parsing and OPTIONS), and then
//! JSON body parsing and native `ws_chat_native::switch_cli`.

// Express refusals are values here (`Err(Response)`), so the error variant is a
// full response body; the same shape is allowed in `native/addon` and
// `native/cdpd` rather than boxing every refusal at every call site.
#![allow(clippy::result_large_err)]

use axum::body::Body;
use axum::http::{Method, Response};
use serde_json::json;

use crate::app::express::{self, RequestCtx};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Route {
    /// `POST /api/sessions/:id/switch-cli`
    Post,
    /// Express's automatic OPTIONS for the one registered method.
    Options,
}

/// Segment view of `/api/<rest>`, one optional trailing slash removed. Express
/// matches literal segments case-insensitively and parameters as `[^/]+?`.
fn segments(path: &str) -> Option<Vec<&str>> {
    let rest = path.strip_prefix("/api/")?;
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    if rest.is_empty() {
        return None;
    }
    let parts: Vec<&str> = rest.split('/').collect();
    if parts.iter().any(|part| part.is_empty()) {
        return None;
    }
    Some(parts)
}

fn literal(part: &str, name: &str) -> bool {
    part.eq_ignore_ascii_case(name)
}

pub fn claim(method: &Method, path: &str) -> Option<Route> {
    let parts = segments(path)?;
    if parts.len() != 3 || !literal(parts[0], "sessions") || !literal(parts[2], "switch-cli") {
        return None;
    }
    match method.as_str() {
        "POST" => Some(Route::Post),
        "OPTIONS" => Some(Route::Options),
        // Other verbs were never registered; Express passed them on.
        _ => None,
    }
}

/// `decodeURIComponent` for the `:id` parameter; `None` is Express's 400.
fn decoded(ctx: &RequestCtx, raw: &str) -> Result<String, Response<Body>> {
    super::download::decode_uri_component(raw)
        .ok_or_else(|| express::error(ctx, 400, "Failed to decode param"))
}

fn unavailable(ctx: &RequestCtx) -> Response<Body> {
    express::json(
        ctx,
        503,
        &json!({
            "error": "CLI 切换接口尚未就绪，请更新原生模块",
            "code": "rust_backend_unavailable",
        }),
        &[],
    )
}

fn error_json(ctx: &RequestCtx, status: u16, message: &str) -> Response<Body> {
    express::json(ctx, status, &json!({ "error": message }), &[])
}

pub(crate) async fn handle_native(
    app: &super::App,
    route: Route,
    ctx: &RequestCtx,
    body: Body,
) -> Response<Body> {
    let parts = segments(&ctx.path).unwrap_or_default();
    let raw = parts.get(1).copied().unwrap_or("");
    let id = match decoded(ctx, raw) {
        Ok(id) => id,
        Err(response) => return response,
    };
    let record = match crate::ws_chat_native::lifecycle::read_record(app, &id).await {
        Ok(record) => record,
        Err(_) => return unavailable(ctx),
    };
    if record["taskExecutionSlot"] == true {
        return error_json(ctx, 404, "session not found");
    }
    if route == Route::Options {
        return super::options(ctx, "POST");
    }
    let body = match express::json_body(ctx, body, express::JSON_LIMIT).await {
        Ok(body) => body,
        Err(error) => return express::error(ctx, error.status, error.reason),
    };
    match crate::ws_chat_native::switch_cli(app, &id, record, body).await {
        Ok((status, body)) => express::json(ctx, status, &body, &[]),
        Err(error) => {
            let safe = multicc_core::api_contract::sanitize(
                &multicc_core::js::JsValue::from(error.as_str()),
                &multicc_core::js::JsString::from("CLI_SWITCH_FAILED"),
            );
            express::json(
                ctx,
                500,
                &json!({"error":safe.to_string_lossy(),"code":"CLI_SWITCH_FAILED"}),
                &[],
            )
        }
    }
}

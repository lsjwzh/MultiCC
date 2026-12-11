//! `/api/agy/quota` HTTP 路由薄包装；核心查询/缓存/渲染逻辑位于 `multicc_cli_relay::agy_quota`。

use axum::body::Body;
use axum::http::Response;

use super::express::{self, RequestCtx};

pub use multicc_cli_relay::agy_quota::{invalidate, query_local_account};

pub async fn handle(ctx: &RequestCtx) -> Response<Body> {
    let body = multicc_cli_relay::agy_quota::query_url(&ctx.original_url).await;
    express::json(ctx, 200, &body, &[("Cache-Control", "no-store")])
}

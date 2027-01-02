//! `GET/HEAD /api/token-usage/relay-out`.
//!
//! Answers the aggregated lender-side ("借道出去") token usage summary derived
//! from `<data_root>/provider-relay-usage.json`.

use axum::body::Body;
use axum::http::Response;
use serde_json::json;

use crate::app::express::{self, RequestCtx};
use crate::app::token_usage_by_role::PUBLIC_ERROR;
use crate::app::App;

pub async fn get_native(app: &App, ctx: &RequestCtx) -> Response<Body> {
    let root = app.data_root.clone();
    let result = tokio::task::spawn_blocking(move || {
        let ledger = multicc_core::relay_usage::read_ledger(&root)?;
        Ok::<_, String>(multicc_core::relay_usage::summarize(
            &ledger,
            chrono::Local::now().date_naive(),
        ))
    })
    .await;
    match result {
        Ok(Ok(summary)) => express::json(ctx, 200, &summary, &[]),
        _ => express::json(ctx, 500, &json!({ "error": PUBLIC_ERROR }), &[]),
    }
}

//! `GET/HEAD /api/token-usage/by-role`.
//!
//! With a truthy `req.query.session` it answers the live role token snapshot
//! (or the fixed empty snapshot when the session has no row); without one it
//! answers the persisted ledger from `multicc_core::usage::read_role_ledger`.
//!
//! `req.query.session` is qs output, so a repeated or bracketed key arrives as an
//! array or object. Those are truthy in JS, yet `Map#get(object)` can never match
//! a string key, so the answer is always the empty snapshot.

use axum::body::Body;
use axum::http::Response;
use multicc_core::http_gate::{query_value, QueryValue};
use serde_json::{json, Value};

use crate::app::express::{self, RequestCtx};
use crate::app::App;

/// What the handler answers when reading the role ledger fails
/// (`PUBLIC_USAGE_ERROR` in the retired Node route).
pub const PUBLIC_ERROR: &str = "Token usage is temporarily unavailable";

/// `EMPTY_ROLE_SNAPSHOT` in src/routes/token-usage.js, in `JSON.stringify`
/// key order. The retired handler used it both for a missing row and for the
/// `main`/`sub` half of the snapshot.
fn empty_snapshot() -> Value {
    json!({ "main": Value::Null, "sub": Value::Null, "subByProvider": [] })
}

fn failure(ctx: &RequestCtx) -> Response<Body> {
    express::json(ctx, 500, &json!({ "error": PUBLIC_ERROR }), &[])
}

pub async fn get_native(app: &App, ctx: &RequestCtx) -> Response<Body> {
    let snapshot = match query_value(&ctx.original_url, "session") {
        QueryValue::Text(session) if !session.is_empty() => app
            .native_chat
            .role_usage_snapshot(&session)
            .await
            .unwrap_or_else(empty_snapshot),
        QueryValue::Missing | QueryValue::Text(_) => {
            let root = app.data_root.clone();
            match tokio::task::spawn_blocking(move || multicc_core::usage::read_role_ledger(&root))
                .await
            {
                Ok(Ok(ledger)) => ledger,
                _ => return failure(ctx),
            }
        }
        QueryValue::List(_) | QueryValue::Object => empty_snapshot(),
    };
    express::json(ctx, 200, &snapshot, &[])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_snapshot_keeps_the_node_shape() {
        assert_eq!(
            multicc_core::js::serde::js_json_stringify(&empty_snapshot()),
            "{\"main\":null,\"sub\":null,\"subByProvider\":[]}"
        );
    }
}

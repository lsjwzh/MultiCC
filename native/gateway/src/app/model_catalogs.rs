//! Model catalog routes retired from Node:
//!
//! * `GET/HEAD /api/opencode/models`      (src/routes/opencode-models.js)
//! * `GET/HEAD /api/qoder/models`         (src/routes/qoder-models.js)
//! * `GET/HEAD /api/grok/models`          (src/routes/grok-models.js)
//! * `GET/HEAD /api/commandcode/models`   (src/routes/commandcode-models.js)
//! * `GET/HEAD /api/codebuddy/models`     (src/routes/codebuddy-models.js)
//! * `GET/HEAD /api/providers/:id/models` (src/routes/provider-models.js)
//! * `GET/HEAD /api/codex/models` and `POST /api/codex/models/sync`
//!   (src/routes/codex-models.js)
//!
//! The picker DTOs use the native command, provider and Codex catalog
//! runtimes. The host entry points remain available while dispatch switches.

use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Response};
use multicc_core::http_gate::{query_value, QueryValue};
use multicc_core::js::serde::value_or_empty;
use serde_json::{json, Value};

use crate::app::express::{self, RequestCtx};

#[path = "provider_cli_catalog.rs"]
mod cli_catalog;
#[path = "provider_model_runtime.rs"]
pub(super) mod provider_runtime;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Catalog {
    OpenCode,
    Qoder,
    Grok,
    Commandcode,
    Codebuddy,
    Agy,
}

impl Catalog {
    fn slug(self) -> &'static str {
        match self {
            Catalog::OpenCode => "opencode",
            Catalog::Qoder => "qoder",
            Catalog::Grok => "grok",
            Catalog::Commandcode => "commandcode",
            Catalog::Codebuddy => "codebuddy",
            Catalog::Agy => "agy",
        }
    }

    /// The literal the retired `mount*` helper used in its 503 body.
    fn unavailable(self) -> &'static str {
        match self {
            Catalog::OpenCode => "opencode models unavailable",
            Catalog::Qoder => "qoder models unavailable",
            Catalog::Grok => "grok models unavailable",
            Catalog::Commandcode => "commandcode models unavailable",
            Catalog::Codebuddy => "codebuddy models unavailable",
            Catalog::Agy => "Antigravity models unavailable",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Route {
    CatalogGet(Catalog),
    CatalogOptions(Catalog),
    /// `/api/providers/:id/models`; the id is decoded from the request path by
    /// [`provider_id_from_path`] so the route stays `Copy`.
    ProviderModelsGet,
    ProviderModelsOptions,
    CodexModelsGet,
    CodexModelsOptions,
    CodexModelsSync,
    CodexModelsSyncOptions,
}

/// The `:id` of `/api/providers/:id/models`, keeping its case. `rest` is the
/// path after `/api/` with one optional trailing slash removed. Express matches
/// the literal segments case-insensitively and then decodes the parameter.
fn provider_id(rest: &str) -> Option<String> {
    const HEAD: &str = "providers/";
    const TAIL: &str = "/models";
    if rest.len() <= HEAD.len() + TAIL.len() {
        return None;
    }
    if !rest.as_bytes()[..HEAD.len()].eq_ignore_ascii_case(HEAD.as_bytes()) {
        return None;
    }
    if !rest.as_bytes()[rest.len() - TAIL.len()..].eq_ignore_ascii_case(TAIL.as_bytes()) {
        return None;
    }
    let raw = &rest[HEAD.len()..rest.len() - TAIL.len()];
    if raw.is_empty() || raw.contains('/') {
        return None;
    }
    // `decodeURIComponent`; Express 400s on a malformed escape, which no client
    // of this route produces, so the literal text is kept instead.
    Some(super::download::decode_uri_component(raw).unwrap_or_else(|| raw.to_string()))
}

/// The decoded `:id` of `/api/providers/:id/models` for a raw request path.
pub fn provider_id_from_path(path: &str) -> Option<String> {
    let rest = path.strip_prefix("/api/")?;
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    provider_id(rest)
}

pub fn claim(method: &Method, path: &str) -> Option<Route> {
    let rest = path.strip_prefix("/api/")?;
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    if provider_id(rest).is_some() {
        return match method.as_str() {
            "GET" | "HEAD" => Some(Route::ProviderModelsGet),
            "OPTIONS" => Some(Route::ProviderModelsOptions),
            _ => None,
        };
    }
    let catalog = match rest.to_ascii_lowercase().as_str() {
        "opencode/models" => Catalog::OpenCode,
        "qoder/models" => Catalog::Qoder,
        "grok/models" => Catalog::Grok,
        "commandcode/models" => Catalog::Commandcode,
        "codebuddy/models" => Catalog::Codebuddy,
        "agy/models" => Catalog::Agy,
        _ => {
            return match (rest.to_ascii_lowercase().as_str(), method.as_str()) {
                ("codex/models", "GET" | "HEAD") => Some(Route::CodexModelsGet),
                ("codex/models", "OPTIONS") => Some(Route::CodexModelsOptions),
                ("codex/models/sync", "POST") => Some(Route::CodexModelsSync),
                ("codex/models/sync", "OPTIONS") => Some(Route::CodexModelsSyncOptions),
                _ => None,
            };
        }
    };
    match method.as_str() {
        "GET" | "HEAD" => Some(Route::CatalogGet(catalog)),
        "OPTIONS" => Some(Route::CatalogOptions(catalog)),
        _ => None,
    }
}

/// This cluster's own share of Express's automatic `OPTIONS` `Allow`, for the
/// front-door union across clusters (`super::OPTIONS_SOURCES`).
///
/// `/api/providers/:id/models` shares its three-segment shape with the
/// providers cluster's `PATCH|DELETE /api/providers/:appType/:id`; `server.js`
/// registered this GET first (`mountProviderModelRoutes`, line 2187 of the
/// retired file, before `mountManagementRoutes`).
pub fn options_share(path: &str) -> Option<String> {
    match claim(&Method::OPTIONS, path)? {
        Route::ProviderModelsOptions | Route::CatalogOptions(_) | Route::CodexModelsOptions => {
            Some("GET,HEAD".to_string())
        }
        Route::CodexModelsSyncOptions => Some("POST".to_string()),
        _ => None,
    }
}

/// `String(req.query.x || '')` — the raw text the retired handlers matched on.
fn query_text(ctx: &RequestCtx, name: &str) -> String {
    multicc_core::http_gate::query_string(&query_value(&ctx.original_url, name))
}

/// `/^(?:1|true)$/i.test(...)`: the refresh/poll convention of every route here
/// except opencode, which compared `=== '1'`.
fn flag(text: &str) -> bool {
    text.eq_ignore_ascii_case("1") || text.eq_ignore_ascii_case("true")
}

/// `!req.query.x` for an Express `qs` value: only `undefined` and `''` are
/// falsy; a repeated key or an object is truthy.
fn query_absent(ctx: &RequestCtx, name: &str) -> bool {
    match query_value(&ctx.original_url, name) {
        QueryValue::Missing => true,
        QueryValue::Text(text) => text.is_empty(),
        _ => false,
    }
}

/// `GET|HEAD /api/{opencode,qoder,grok,commandcode,codebuddy,agy}/models`.
pub async fn catalog(
    app: &std::sync::Arc<super::App>,
    catalog: Catalog,
    ctx: &RequestCtx,
) -> Response<Body> {
    if catalog == Catalog::Agy {
        let refresh = flag(&query_text(ctx, "refresh"));
        let raw_account = query_text(ctx, "accountId");
        let explicit_id = (!raw_account.trim().is_empty()).then_some(raw_account.trim());
        let result = tokio::time::timeout(
            Duration::from_secs(25),
            super::agy_catalog::resolve_models(explicit_id, refresh),
        )
        .await;
        return match result {
            Ok(Ok(found)) => express::json(
                ctx,
                200,
                &json!({
                    "models": found.models,
                    "current": found.current,
                    "efforts": {"agy": found.concrete.as_ref().map(multicc_core::agy_models::effort_spec)
                        .unwrap_or_else(|| json!(multicc_core::cli_capability::effort_of("agy")))},
                    "source": found.source,
                    "cached": found.cached,
                }),
                &[],
            ),
            Ok(Err(err)) => express::json(ctx, 503, &json!({ "error": err, "models": [] }), &[]),
            Err(_) => express::json(
                ctx,
                503,
                &json!({ "error": catalog.unavailable(), "models": [] }),
                &[],
            ),
        };
    }
    // opencode's retired handler used `String(...) === '1'`; the others accept
    // `1` and `true` case-insensitively.
    let raw = query_text(ctx, "refresh");
    let refresh = if catalog == Catalog::OpenCode {
        raw == "1"
    } else {
        flag(&raw)
    };
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    match cli_catalog::query(&home, &app.data_root, catalog, refresh).await {
        Ok(answer) => express::json(ctx, 200, &answer, &[]),
        Err(error) => express::json(ctx, 503, &json!({"error":error,"models":[]}), &[]),
    }
}

pub async fn provider_native(app: &std::sync::Arc<super::App>, ctx: &RequestCtx) -> Response<Body> {
    let Some(id) = provider_id_from_path(&ctx.path) else {
        return express::json(ctx, 404, &json!({"error":"provider not found"}), &[]);
    };
    let refresh = flag(&query_text(ctx, "refresh"));
    let (status, body) = provider_runtime::provider(app, &id, refresh)
        .await
        .unwrap_or_else(|_| (500, json!({"error":"provider catalog lookup failed"})));
    express::json(ctx, status, &body, &[("Cache-Control", "no-store")])
}

pub async fn codex_native(
    app: &std::sync::Arc<super::App>,
    ctx: &RequestCtx,
    body: &Value,
    sync: bool,
) -> Response<Body> {
    let query_provider = query_text(ctx, "providerId");
    let body_provider = value_or_empty(body.get("providerId"));
    let id = if !query_provider.is_empty() {
        query_provider.as_str()
    } else if !body_provider.is_empty() {
        body_provider.as_str()
    } else {
        "codex-official"
    };
    let refresh = flag(&query_text(ctx, "refresh"));
    let wait = !sync && query_absent(ctx, "providerId") && query_absent(ctx, "poll");
    let poll_only = !sync && !refresh && flag(&query_text(ctx, "poll"));
    let (status, body) = provider_runtime::codex(app, id, refresh, poll_only, wait)
        .await
        .unwrap_or_else(|_| (500, json!({"error":"codex catalog refresh failed"})));
    express::json(ctx, status, &body, &[("Cache-Control", "no-store")])
}

/// Keep the model listings of lanes smart routing can land on fresh enough to
/// read on the request path. Asked only when the lane's saved listing is older
/// than `max_age_ms`; one fetch per lane runs at a time, in the background.
pub async fn ensure_lane_listing(app: &std::sync::Arc<super::App>, lane: &str, max_age_ms: f64) {
    let catalog = match lane {
        "codebuddy" => Catalog::Codebuddy,
        "grok" => Catalog::Grok,
        _ => return,
    };
    if multicc_core::lane_models::has_fresh_listing(
        &app.data_root,
        lane,
        super::now_ms() as f64,
        max_age_ms,
    ) {
        return;
    }
    static IN_FLIGHT: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> =
        std::sync::OnceLock::new();
    let in_flight =
        IN_FLIGHT.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()));
    {
        let mut set = in_flight.lock().unwrap_or_else(|e| e.into_inner());
        if !set.insert(lane.to_string()) {
            return;
        }
    }
    let app = app.clone();
    let lane_owned = lane.to_string();
    tokio::spawn(async move {
        let root = app.data_root.clone();
        let _ = cli_catalog::query(&app.home_dir, &root, catalog, false).await;
        if let Ok(mut set) = in_flight.lock() {
            set.remove(&lane_owned);
        }
    });
}

#[cfg(test)]
mod agy_tests {
    use super::*;

    // Parsing lives with its cache in `super::agy_catalog`; this module only
    // owns the route shape.
    #[test]
    fn agy_catalog_route_is_claimed() {
        assert_eq!(
            claim(&Method::GET, "/api/agy/models"),
            Some(Route::CatalogGet(Catalog::Agy))
        );
    }
}

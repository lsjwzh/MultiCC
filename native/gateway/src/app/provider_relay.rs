//! Shared scoped admission and read-only relay model surfaces. The native
//! entry points use the relay share store and the provider catalog snapshots.

use axum::body::Body;
use axum::http::{Method, Response};
use multicc_core::http_gate::{self, query_value, QueryValue};
use multicc_core::js::serde::{js_string, truthy};
use multicc_core::js::string::js_trim;
use multicc_core::provider_registry::relay_models_of;
use multicc_core::relay_model_catalog::{normalize_models, revision};
use multicc_core::{http_entry, js::JsString};
use serde_json::{json, Map, Value};
#[cfg(test)]
use sha2::{Digest, Sha256};

use super::App;
use crate::app::express::{self, RequestCtx};
use crate::host_port;

const HOST_PATH: &str = "/api/__host/provider-relay";
const NO_STORE: &[(&str, &str)] = &[("Cache-Control", "no-store")];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Route {
    Models,
    Options,
}

fn path_parts(path: &str) -> Option<(&'static str, &str)> {
    let path = path.strip_suffix('/').unwrap_or(path);
    let parts: Vec<&str> = path.split('/').collect();
    match parts.as_slice() {
        ["", prefix, id, remote, models]
            if prefix.eq_ignore_ascii_case("claude-proxy")
                && !id.is_empty()
                && remote.eq_ignore_ascii_case("remote")
                && models.eq_ignore_ascii_case("models") =>
        {
            Some(("claude", id))
        }
        ["", prefix, id, models]
            if prefix.eq_ignore_ascii_case("codex-proxy")
                && !id.is_empty()
                && models.eq_ignore_ascii_case("models") =>
        {
            Some(("codex", id))
        }
        _ => None,
    }
}

pub fn claim(method: &Method, path: &str) -> Option<Route> {
    path_parts(path)?;
    match method.as_str() {
        "GET" | "HEAD" => Some(Route::Models),
        "OPTIONS" => Some(Route::Options),
        _ => None,
    }
}

/// Admit a relay request with the same scoped store that issues and revokes
/// its credential. Call this once, before the body is read or a WS upgrades.
pub async fn admission_native(
    app: &App,
    ctx: &RequestCtx,
    peer: &str,
) -> Result<Vec<(String, String)>, Box<Response<Body>>> {
    if app.lan_only && !http_gate::is_private_network_address(peer) {
        return Err(Box::new(express::json(
            ctx,
            403,
            &http_gate::public_peer_rejected_dto(&ctx.ids),
            &[],
        )));
    }
    let snapshot = app.auth.snapshot().await.ok();
    if let Some(snapshot) = &snapshot {
        if snapshot.shutting_down {
            return Err(Box::new(express::json(
                ctx,
                503,
                &http_gate::error_dto("SERVER_SHUTTING_DOWN", "server is shutting down", &[], &ctx.ids),
                &[("Retry-After", "1")],
            )));
        }
        if ctx.method == Method::GET
            && http_gate::verify_access_token(
                &snapshot.secret,
                http_gate::query_token(&ctx.original_url).as_deref(),
            )
        {
            let cookie = super::auth::cookie(ctx, &snapshot.secret)
                .map_err(|_| Box::new(express::error(ctx, 500, "authentication cookie failed")))?;
            return Ok(vec![("Set-Cookie".into(), cookie)]);
        }
    }
    if http_entry::relay_path(&JsString::from_rust_str(&ctx.path)) {
        let credential = ctx
            .headers
            .get("x-api-key")
            .filter(|key| !key.is_empty())
            .map(str::to_string)
            .or_else(|| {
                let value = JsString::from_rust_str(ctx.headers.get("authorization")?);
                http_entry::bearer(&value).map(|key| key.to_string_lossy())
            });
        if let Some(key) = credential
            .as_deref()
            .map(js_trim)
            .filter(|key| key.starts_with("mcr1."))
        {
            let verdict = super::agy_accounts::relay_share_operation(
                app,
                "authorize",
                json!({"credential":key,"pathname":ctx.path,"method":ctx.method.as_str()}),
            )
            .await
            .map_err(|_| Box::new(express::error(ctx, 500, "relay authorization failed")))?;
            if verdict["ok"] == true {
                return Ok(Vec::new());
            }
        }
    }
    let Some(snapshot) = snapshot else {
        return Err(Box::new(express::json(
            ctx,
            403,
            &http_gate::auth_required_dto(&ctx.ids),
            &[],
        )));
    };
    match app.gate(ctx, peer, &snapshot).await {
        None => Ok(Vec::new()),
        Some(refusal) => Err(Box::new(refusal)),
    }
}

pub(crate) async fn admission_for_app(
    app: &App,
    ctx: &RequestCtx,
    peer: &str,
    host: u16,
) -> Result<Vec<(String, String)>, Box<Response<Body>>> {
    if app.node_enabled {
        return admission(ctx, peer, host).await;
    }
    if !app.auth.has_local() {
        return Err(Box::new(super::auth_runtime_absent()));
    }
    admission_native(app, ctx, peer).await
}

pub(crate) async fn provider_name(
    app: &std::sync::Arc<App>,
    kind: &'static str,
    id: &str,
) -> Result<Option<String>, String> {
    let app = app.clone();
    let id = id.to_owned();
    tokio::task::spawn_blocking(move || {
        let summary = super::providers::records::summary(&app, kind, &id)?;
        Ok(summary.map(|record| {
            record["name"].as_str().filter(|name| !name.trim().is_empty())
                .unwrap_or(&id).to_owned()
        }))
    })
    .await
    .map_err(|error| error.to_string())?
}

/// Invoke the existing Rust HTTP admission owner with the original peer and
/// headers, never the loopback host-port identity. The bridge preserves relay
/// revocation/accounting, machine/fleet grants, bootstrap cookies and metrics.
/// Both model and quota relay routes must call this before their handlers.
pub async fn admission(
    ctx: &RequestCtx,
    peer: &str,
    host: u16,
) -> Result<Vec<(String, String)>, Box<Response<Body>>> {
    let headers: Map<String, Value> = ctx
        .headers
        .names()
        .map(|name| {
            (
                name.to_string(),
                Value::String(ctx.headers.get(name).unwrap_or_default().to_string()),
            )
        })
        .collect();
    let answer = host_port::call(
        host,
        HOST_PATH,
        &json!({
            "op": "admission",
            "request": {
                "method": ctx.method.as_str(), "path": ctx.path,
                "originalUrl": ctx.original_url, "peer": peer,
                "headers": headers, "id": ctx.ids.0, "correlationId": ctx.ids.1,
            },
        }),
    )
    .await
    .map_err(|_| {
        Box::new(express::error(
            ctx,
            503,
            "authentication runtime unavailable",
        ))
    })?;
    let headers: Vec<(String, String)> = answer
        .get("headers")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(name, value)| Some((name.clone(), value.as_str()?.to_string())))
        .collect();
    if answer.get("allowed") == Some(&Value::Bool(true)) {
        return Ok(headers);
    }
    let refs: Vec<(&str, &str)> = headers
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    if let Some(location) = answer.get("location").and_then(Value::as_str) {
        let mut response = express::redirect(ctx, location);
        append_headers(&mut response, &headers);
        return Err(Box::new(response));
    }
    let Some(status) = answer
        .get("status")
        .and_then(Value::as_u64)
        .filter(|status| (400..=599).contains(status))
    else {
        return Err(Box::new(express::error(
            ctx,
            503,
            "authentication runtime unavailable",
        )));
    };
    Err(Box::new(express::json(
        ctx,
        status as u16,
        answer.get("body").unwrap_or(&Value::Null),
        &refs,
    )))
}

pub fn append_headers(response: &mut Response<Body>, headers: &[(String, String)]) {
    for (name, value) in headers {
        if let (Ok(name), Ok(value)) = (
            axum::http::HeaderName::try_from(name.as_str()),
            axum::http::HeaderValue::try_from(value.as_str()),
        ) {
            response.headers_mut().append(name, value);
        }
    }
}

fn text(value: Option<&Value>) -> String {
    value
        .filter(|value| truthy(value))
        .map(js_string)
        .unwrap_or_default()
}

fn should_refresh(app_type: &str, method: &Method, url: &str) -> bool {
    app_type == "codex"
        && *method == Method::GET
        && matches!(query_value(url, "refresh"), QueryValue::Text(value) if value == "1" || value.eq_ignore_ascii_case("true"))
}

pub async fn handle(route: Route, ctx: &RequestCtx, host: u16) -> Response<Body> {
    if route == Route::Options {
        return super::options(ctx, "GET,HEAD");
    }
    let Some((app_type, raw_id)) = path_parts(&ctx.path) else {
        return express::error(ctx, 404, "not found");
    };
    let Some(id) = super::download::decode_uri_component(raw_id) else {
        return express::error(ctx, 400, "Failed to decode param");
    };
    let refresh = should_refresh(app_type, &ctx.method, &ctx.original_url);
    let answer = host_port::call(
        host,
        HOST_PATH,
        &json!({ "op": "catalogFacts", "appType": app_type, "id": id, "refresh": refresh }),
    )
    .await;
    let Ok(facts) = answer else {
        return express::json(
            ctx,
            500,
            &json!({"ok": false, "reason": "catalog_unavailable"}),
            NO_STORE,
        );
    };
    let (status, body) = source_catalog(&facts, app_type, &id, super::now_ms());
    express::json(ctx, status, &body, NO_STORE)
}

pub async fn handle_native(
    app: &std::sync::Arc<App>,
    route: Route,
    ctx: &RequestCtx,
) -> Response<Body> {
    if route == Route::Options {
        return super::options(ctx, "GET,HEAD");
    }
    let Some((app_type, raw_id)) = path_parts(&ctx.path) else {
        return express::error(ctx, 404, "not found");
    };
    let Some(id) = super::download::decode_uri_component(raw_id) else {
        return express::error(ctx, 400, "Failed to decode param");
    };
    let task = app.clone();
    let provider_id = id.clone();
    let result = tokio::task::spawn_blocking(move || {
        super::providers::records::summary(&task, app_type, &provider_id)
    })
    .await;
    let Ok(Ok(summary)) = result else {
        return express::json(
            ctx,
            500,
            &json!({"ok":false,"reason":"catalog_unavailable"}),
            NO_STORE,
        );
    };
    let catalog = if app_type == "codex"
        && summary
            .as_ref()
            .is_some_and(|row| row["isOfficial"] == true)
    {
        let refresh = should_refresh(app_type, &ctx.method, &ctx.original_url);
        super::model_catalogs::provider_runtime::codex(app, &id, refresh, !refresh, refresh)
            .await
            .ok()
            .map(|(_, catalog)| catalog)
    } else {
        None
    };
    let (status, body) = source_catalog(
        &json!({"summary":summary,"catalog":catalog}),
        app_type,
        &id,
        super::now_ms(),
    );
    express::json(ctx, status, &body, NO_STORE)
}

fn source_catalog(facts: &Value, app_type: &str, id: &str, now: i64) -> (u16, Value) {
    let Some(summary) = facts.get("summary").filter(|value| truthy(value)) else {
        return (
            404,
            json!({"ok": false, "reason": "not_found", "appType": app_type, "providerId": id}),
        );
    };
    let catalog = facts.get("catalog");
    let discovered = catalog
        .and_then(|catalog| catalog.get("models"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|item| text(item.get("model")));
    let models = normalize_models(relay_models_of(Some(summary)).into_iter().chain(discovered));
    if models.is_empty() {
        return (
            200,
            json!({"ok": false, "reason": "catalog_empty", "appType": app_type, "providerId": id}),
        );
    }
    let preferred = text(summary.get("model"));
    let preferred = js_trim(&preferred);
    let preferred = if models.iter().any(|model| model == preferred) {
        preferred
    } else {
        &models[0]
    };
    let revision_input =
        serde_json::to_vec(&json!({"preferredModel": preferred, "models": models}))
            .expect("model catalog serializes");
    let revision = revision(&revision_input);
    let fetched_at = catalog
        .and_then(|catalog| catalog.get("fetchedAt"))
        .filter(|value| truthy(value))
        .or_else(|| catalog.and_then(|catalog| catalog.get("catalogFetchedAt")))
        .filter(|value| truthy(value))
        .cloned()
        .unwrap_or(Value::Null);
    (
        200,
        json!({
            "ok": true, "version": 1, "appType": app_type, "providerId": id,
            "preferredModel": preferred, "models": models, "revision": revision,
            "generatedAt": now, "catalogFetchedAt": fetched_at,
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refresh_is_explicit_and_restricted_to_codex_get() {
        assert!(should_refresh(
            "codex",
            &Method::GET,
            "/codex-proxy/a/models?refresh=1"
        ));
        assert!(should_refresh(
            "codex",
            &Method::GET,
            "/codex-proxy/a/models?refresh=true"
        ));
        assert!(!should_refresh(
            "codex",
            &Method::GET,
            "/codex-proxy/a/models"
        ));
        assert!(!should_refresh(
            "codex",
            &Method::HEAD,
            "/codex-proxy/a/models?refresh=1"
        ));
        assert!(!should_refresh(
            "claude",
            &Method::GET,
            "/claude-proxy/a/remote/models?refresh=1"
        ));
    }

    #[test]
    fn relay_model_paths_keep_express_matching_and_method_boundaries() {
        for path in [
            "/claude-proxy/A%2Fb/remote/models",
            "/codex-proxy/AbC/models",
            "/CODEX-proxy/AbC/Models/",
        ] {
            assert_eq!(claim(&Method::GET, path), Some(Route::Models));
            assert_eq!(claim(&Method::HEAD, path), Some(Route::Models));
            assert_eq!(claim(&Method::OPTIONS, path), Some(Route::Options));
            assert_eq!(claim(&Method::POST, path), None);
        }
        for path in [
            "/codex-proxy//models",
            "/codex-proxy/a/models//",
            "/codex-proxy/a/models/x",
            "/claude-proxy/a/models",
        ] {
            assert_eq!(claim(&Method::GET, path), None);
        }
    }

    #[test]
    fn claude_official_source_uses_the_current_fallback_catalog() {
        let (status, catalog) = source_catalog(
            &json!({"summary": {
                "appType": "claude", "isOfficial": true, "model": "", "modelOptions": []
            }}),
            "claude",
            "official",
            5000,
        );
        assert_eq!(status, 200);
        assert_eq!(catalog["ok"], true);
        let models = catalog["models"].as_array().unwrap();
        assert!(models.contains(&json!("claude-haiku-4-5")));
        assert!(models.contains(&json!("claude-sonnet-5")));
        assert_eq!(catalog["preferredModel"], models[0]);
        assert_eq!(catalog["generatedAt"], 5000);
    }

    #[test]
    fn codex_catalog_combines_account_snapshot_and_preserves_revision_contract() {
        let (status, catalog) = source_catalog(
            &json!({
                "summary": {"model": "gpt-6.1-sol", "modelOptions": ["gpt-6-astra", "bad model"]},
                "catalog": {"models": [{"model": "gpt-6-astra"}, {"model": "vendor/model:v2"}], "catalogFetchedAt": 4900}
            }),
            "codex",
            "official",
            5000,
        );
        assert_eq!(status, 200);
        assert_eq!(
            catalog["models"],
            json!(["gpt-6.1-sol", "gpt-6-astra", "vendor/model:v2"])
        );
        assert_eq!(catalog["preferredModel"], "gpt-6.1-sol");
        assert_eq!(catalog["catalogFetchedAt"], 4900);
        let digest = format!("{:x}", Sha256::digest(br#"{"preferredModel":"gpt-6.1-sol","models":["gpt-6.1-sol","gpt-6-astra","vendor/model:v2"]}"#));
        assert_eq!(catalog["revision"], &digest[..24]);
    }

    #[test]
    fn missing_and_empty_catalogs_keep_distinct_statuses() {
        let (status, body) = source_catalog(&json!({"summary": null}), "codex", "missing", 0);
        assert_eq!(status, 404);
        assert_eq!(body["reason"], "not_found");
        let (status, body) = source_catalog(
            &json!({"summary": {"model": "bad model"}}),
            "codex",
            "empty",
            0,
        );
        assert_eq!(status, 200);
        assert_eq!(body["reason"], "catalog_empty");
        assert_eq!(
            normalize_models((0..120).map(|i| format!("model-{i}"))).len(),
            100
        );
    }
}

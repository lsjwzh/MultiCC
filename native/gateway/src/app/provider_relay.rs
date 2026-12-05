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
                &http_gate::error_dto(
                    "SERVER_SHUTTING_DOWN",
                    "server is shutting down",
                    &[],
                    &ctx.ids,
                ),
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
            // 显式携带了 mcr1. 借道分享凭据却未通过校验（已撤销、错误密钥或跨作用域）时，
            // 必须立即 fail-closed 拒绝，绝不能降级走 127.0.0.1 本地免密。
            let html = ctx
                .headers
                .get("accept")
                .is_some_and(|accept| accept.contains("text/html"));
            if html || (!ctx.path.starts_with("/api/") && ctx.method == Method::GET) {
                let target = format!(
                    "/login?redirect={}",
                    http_gate::encode_uri_component(&ctx.original_url)
                );
                return Err(Box::new(express::redirect(ctx, &target)));
            }
            return Err(Box::new(express::json(
                ctx,
                403,
                &http_gate::auth_required_dto(&ctx.ids),
                &[],
            )));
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
            record["name"]
                .as_str()
                .filter(|name| !name.trim().is_empty())
                .unwrap_or(&id)
                .to_owned()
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

const MAX_INFERENCE_BODY_BYTES: usize = 32 * 1024 * 1024;
const INFERENCE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// 解析无 Node 推理代理路径：`/claude-proxy/<providerId>/(aux|remote)/<tail...>`。
/// `/remote/models`、`/remote/quota`、`/remote/cli-turn` 由其它路由接管，不在此处认领。
fn parse_inference_path(path: &str) -> Option<(&str, bool, &str)> {
    let rest = path.strip_prefix("/claude-proxy/")?;
    let (raw_id, after_id) = rest.split_once('/')?;
    if raw_id.is_empty() {
        return None;
    }
    let (segment, tail) = match after_id.split_once('/') {
        Some((seg, tail)) => (seg, tail),
        None => (after_id, ""),
    };
    let is_remote = if segment.eq_ignore_ascii_case("remote") {
        true
    } else if segment.eq_ignore_ascii_case("aux") {
        false
    } else {
        return None;
    };
    let tail_clean = tail.trim_end_matches('/');
    if is_remote
        && (tail_clean.eq_ignore_ascii_case("models")
            || tail_clean.eq_ignore_ascii_case("quota")
            || tail_clean.eq_ignore_ascii_case("cli-turn"))
    {
        return None;
    }
    Some((raw_id, is_remote, tail))
}

pub fn claims_inference(path: &str) -> bool {
    parse_inference_path(path).is_some()
}

fn provider_upstream_config(record: &Value) -> (Option<String>, Option<String>) {
    let env = record
        .get("settingsConfig")
        .and_then(|s| s.get("env"))
        .and_then(Value::as_object);
    let pick_str = |v: Option<&Value>| {
        v.and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let base_url = pick_str(env.and_then(|e| e.get("ANTHROPIC_BASE_URL")))
        .or_else(|| pick_str(record.get("baseUrl")));
    let token = pick_str(env.and_then(|e| e.get("ANTHROPIC_AUTH_TOKEN")))
        .or_else(|| pick_str(env.and_then(|e| e.get("ANTHROPIC_API_KEY"))))
        .or_else(|| pick_str(record.get("authToken")))
        .or_else(|| pick_str(record.get("apiKey")));
    (base_url, token)
}

fn build_upstream_url(base_url: &str, tail: &str, query: Option<&str>) -> String {
    let base = base_url.trim_end_matches('/');
    let mut tail_clean = tail.trim_start_matches('/');
    if base.ends_with("/v1") && (tail_clean == "v1" || tail_clean.starts_with("v1/")) {
        tail_clean = tail_clean
            .strip_prefix("v1/")
            .or_else(|| tail_clean.strip_prefix("v1"))
            .unwrap_or(tail_clean);
    }
    let mut url = if tail_clean.is_empty() {
        base.to_owned()
    } else {
        format!("{base}/{tail_clean}")
    };
    if let Some(q) = query.filter(|q| !q.is_empty()) {
        url.push('?');
        url.push_str(q);
    }
    url
}

fn is_loopback_target(raw: &str) -> bool {
    url::Url::parse(raw)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
        .is_some_and(|host| {
            host == "127.0.0.1" || host == "localhost" || host == "::1" || host == "[::1]"
        })
}

/// 无 Node 模式下的 `/claude-proxy/<providerId>/(aux|remote)/*` 推理代理转发：
/// - `remote` 走 scoped relay 分享鉴权（`admission_for_app`）
/// - `aux` 走常规本地鉴权（`app.gate`）
/// - 上游返回的 `anthropic-ratelimit-*` 响应头同步写入 `provider-quota-history.db`
pub async fn handle_inference(
    app: std::sync::Arc<App>,
    request: axum::http::Request<Body>,
    peer: std::net::SocketAddr,
) -> Response<Body> {
    use http_body_util::BodyExt;

    let (parts, body) = request.into_parts();
    let ctx = RequestCtx::new(&parts);
    let Some((raw_id, is_remote, tail)) = parse_inference_path(&ctx.path) else {
        return express::error(&ctx, 404, "not found");
    };
    let tail_owned = tail.to_owned();
    let query_owned = parts.uri.query().map(str::to_owned);
    let Some(provider_id) = super::download::decode_uri_component(raw_id) else {
        return express::error(&ctx, 400, "Failed to decode param");
    };

    let peer_str = peer.ip().to_string();
    let extra_headers = if is_remote {
        match admission_for_app(&app, &ctx, &peer_str, 0).await {
            Ok(headers) => headers,
            Err(refusal) => return *refusal,
        }
    } else {
        if !app.auth.has_local() {
            return super::auth_runtime_absent();
        }
        let snapshot = match app.auth.snapshot().await {
            Ok(s) => s,
            Err(_) => return super::auth_runtime_absent(),
        };
        if snapshot.shutting_down {
            return express::json(
                &ctx,
                503,
                &http_gate::error_dto(
                    "SERVER_SHUTTING_DOWN",
                    "server is shutting down",
                    &[],
                    &ctx.ids,
                ),
                &[("Retry-After", "1")],
            );
        }
        if let Some(refusal) = app.gate(&ctx, &peer_str, &snapshot).await {
            return refusal;
        }
        Vec::new()
    };

    let lookup_app = app.clone();
    let lookup_id = provider_id.clone();
    let record = match tokio::task::spawn_blocking(move || {
        super::providers::records::lookup(&lookup_app, "claude", &lookup_id)
    })
    .await
    {
        Ok(Ok(Some(row))) => row,
        Ok(Ok(None)) => {
            return express::json(
                &ctx,
                404,
                &json!({"error": "provider not found", "code": "PROVIDER_NOT_FOUND"}),
                NO_STORE,
            );
        }
        _ => {
            return express::json(
                &ctx,
                500,
                &json!({"error": "provider lookup failed", "code": "PROVIDER_LOOKUP_FAILED"}),
                NO_STORE,
            );
        }
    };

    let (base_url, token) = provider_upstream_config(&record);
    let Some(base_url) = base_url else {
        return express::json(
            &ctx,
            502,
            &json!({"error": "provider baseUrl not configured", "code": "PROVIDER_BASE_URL_MISSING"}),
            NO_STORE,
        );
    };

    let target_url = build_upstream_url(&base_url, &tail_owned, query_owned.as_deref());
    let collected = match http_body_util::Limited::new(body, MAX_INFERENCE_BODY_BYTES)
        .collect()
        .await
    {
        Ok(bytes) => bytes.to_bytes(),
        Err(_) => {
            return express::json(
                &ctx,
                413,
                &json!({"error": "request body too large", "code": "PAYLOAD_TOO_LARGE"}),
                NO_STORE,
            );
        }
    };

    let mut client_builder = reqwest::Client::builder().timeout(INFERENCE_TIMEOUT);
    if is_loopback_target(&target_url) {
        client_builder = client_builder.no_proxy();
    }
    let client = match client_builder.build() {
        Ok(c) => c,
        Err(error) => {
            return express::json(
                &ctx,
                502,
                &json!({"error": format!("proxy client error: {error}"), "code": "PROXY_CLIENT_ERROR"}),
                NO_STORE,
            );
        }
    };

    let method = reqwest::Method::from_bytes(parts.method.as_str().as_bytes())
        .unwrap_or(reqwest::Method::POST);
    let mut req_builder = client.request(method, &target_url);
    for (name, value) in parts.headers.iter() {
        let lower = name.as_str().to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "host"
                | "connection"
                | "content-length"
                | "transfer-encoding"
                | "authorization"
                | "x-api-key"
                | "x-access-token"
                | "cookie"
                | "keep-alive"
                | "proxy-connection"
                | "te"
                | "trailer"
                | "upgrade"
        ) {
            continue;
        }
        if let Ok(val) = value.to_str() {
            req_builder = req_builder.header(name.as_str(), val);
        }
    }
    if let Some(auth_token) = token {
        req_builder = req_builder.header("Authorization", format!("Bearer {auth_token}"));
    }
    if !collected.is_empty() {
        req_builder = req_builder.body(collected);
    }

    let upstream = match req_builder.send().await {
        Ok(resp) => resp,
        Err(error) => {
            return express::json(
                &ctx,
                502,
                &json!({"error": format!("upstream request failed: {error}"), "code": "UPSTREAM_UNREACHABLE"}),
                NO_STORE,
            );
        }
    };

    let status = upstream.status().as_u16();
    let mut header_map = Map::new();
    let mut response_headers: Vec<(String, String)> = Vec::new();
    for (name, value) in upstream.headers().iter() {
        let key = name.as_str().to_ascii_lowercase();
        if matches!(
            key.as_str(),
            "connection" | "transfer-encoding" | "content-length" | "keep-alive"
        ) {
            continue;
        }
        if let Ok(text_val) = value.to_str() {
            header_map.insert(key, Value::String(text_val.to_owned()));
            response_headers.push((name.as_str().to_owned(), text_val.to_owned()));
        }
    }

    if let Some(summary) = multicc_core::claude_quota::extract(&header_map) {
        let now = super::now_ms();
        let data_root = app.data_root.clone();
        let history_app = app.clone();
        let pid = provider_id.clone();
        let _ = tokio::task::spawn_blocking(move || {
            if let Ok(mut guard) = history_app.provider_limit_history.lock() {
                super::provider_limit_history::record(
                    &data_root, "claude", &pid, &summary, now, &mut guard,
                );
            }
        })
        .await;
    }

    let resp_bytes = match upstream.bytes().await {
        Ok(b) => b,
        Err(error) => {
            return express::json(
                &ctx,
                502,
                &json!({"error": format!("upstream read failed: {error}"), "code": "UPSTREAM_READ_ERROR"}),
                NO_STORE,
            );
        }
    };

    let mut builder = Response::builder().status(status);
    for (name, val) in response_headers {
        if let (Ok(hn), Ok(hv)) = (
            axum::http::HeaderName::try_from(name.as_str()),
            axum::http::HeaderValue::try_from(val.as_str()),
        ) {
            builder = builder.header(hn, hv);
        }
    }
    let mut response = builder
        .body(Body::from(resp_bytes))
        .unwrap_or_else(|_| express::error(&ctx, 502, "failed to build proxy response"));
    append_headers(&mut response, &extra_headers);
    response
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

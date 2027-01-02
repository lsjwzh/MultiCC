//! Provider routes retired from `src/routes/providers.js`:
//!
//! * `GET/HEAD /api/providers`, `POST /api/providers`
//! * `GET/HEAD /api/providers/stats`
//! * `POST /api/providers/import`
//! * `PATCH|DELETE /api/providers/:appType/:id`
//! * `POST /api/providers/:appType/:id/probe`
//! * `POST /api/providers/:appType/:id/reassign-sessions`
//! * `POST /api/providers/:appType/:id/relay-share`
//! * `POST /api/providers/:appType/:id/relay-models/sync`
//! * `GET|HEAD /api/providers/:appType/:id/relay-import-code`
//! * `GET|HEAD /api/provider-relay-shares`, `DELETE .../:id`, `GET .../:id/code`
//! * `GET|HEAD|PUT /api/provider-defaults`
//! * `POST /api/providers/:appType/:id/speedtest` (one buffered JSON answer,
//!   never SSE: `src/providers/speedtest-request.js` collected the whole body
//!   and called `res.json` once)
//! * `GET|HEAD /api/v1/providers` (the same provider summaries, projected
//!   through `toProviderDto` and wrapped in the API metadata envelope)
//!
//! The route layer preserves the public DTOs. Provider records, defaults and
//! relay shares use the production stores. The compatibility host still
//! supplies live session detachment, reassignment and CLI probe operations.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Method, Response};
use multicc_core::http_gate::{query_param, query_string, query_value, QueryParam, QueryValue};
use multicc_core::js::serde::{js_string, truthy, value_or_empty};
use multicc_core::js::string::js_trim;
use multicc_core::local_cli_sync;
use multicc_core::provider_misc::{api_meta, to_provider_dto};
use multicc_core::provider_registry::{
    self, create_payload, defaults_updates, encode_relay_share_code, finish_provider_lookup,
    import_error_dto, invalid_defaults_error, provider_cli_facts_from_json, provider_id_step,
    reassign_dry_run, reassign_target_id, relay_models_of, relay_route_from_base_url,
    relay_share_mode, relay_share_urls, stored_relay_mode, update_payload, ProviderIdStep,
};
use multicc_core::public_safety::{public_error, sanitize_public_text};
use serde_json::{json, Map, Value};

use crate::app::express::{self, RequestCtx};
use crate::app::App;

#[path = "provider_catalog_view.rs"]
pub(super) mod catalog_view;
#[path = "provider_diagnostics.rs"]
mod diagnostics;
#[path = "provider_records.rs"]
pub(super) mod records;
#[path = "provider_sessions.rs"]
pub(super) mod sessions;
use records::share_call;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Route {
    CatalogGet,
    CatalogOptions,
    StatsGet,
    StatsOptions,
    ImportPost,
    ImportOptions,
    CreatePost,
    ProviderPatch,
    ProviderDelete,
    ProviderOptions,
    ProbePost,
    ProbeOptions,
    ReassignPost,
    ReassignOptions,
    RelaySharePost,
    RelayShareOptions,
    RelayModelsSyncPost,
    RelayModelsSyncOptions,
    RelayImportCodeGet,
    RelayImportCodeOptions,
    RelaySharesGet,
    RelaySharesOptions,
    RelayShareDelete,
    RelayShareDeleteOptions,
    RelayShareCodeGet,
    RelayShareCodeOptions,
    DefaultsGet,
    DefaultsPut,
    DefaultsOptions,
    LocalCliGet,
    LocalCliOptions,
    SyncLocalPost,
    SyncLocalOptions,
    SpeedtestPost,
    SpeedtestOptions,
    V1ProvidersGet,
    V1ProvidersOptions,
}

fn get_like(method: &Method) -> bool {
    matches!(method.as_str(), "GET" | "HEAD")
}

impl Route {
    /// The methods this cluster registers when this route answers Express's
    /// automatic OPTIONS. Shared by the responder and by the front-door union
    /// (`super::OPTIONS_SOURCES`) so the two can never drift.
    fn allow(self) -> Option<&'static str> {
        Some(match self {
            Route::CatalogOptions => "GET,HEAD,POST",
            Route::StatsOptions
            | Route::RelayImportCodeOptions
            | Route::RelaySharesOptions
            | Route::RelayShareCodeOptions
            | Route::V1ProvidersOptions
            | Route::LocalCliOptions => "GET,HEAD",
            Route::ImportOptions
            | Route::ProbeOptions
            | Route::ReassignOptions
            | Route::RelayShareOptions
            | Route::RelayModelsSyncOptions
            | Route::SpeedtestOptions
            | Route::SyncLocalOptions => "POST",
            Route::ProviderOptions => "PATCH,DELETE",
            Route::RelayShareDeleteOptions => "DELETE",
            Route::DefaultsOptions => "GET,HEAD,PUT",
            _ => return None,
        })
    }
}

/// This cluster's own share of Express's automatic `OPTIONS` `Allow`, for the
/// front-door union across clusters (`super::OPTIONS_SOURCES`).
///
/// Only `/api/providers/:appType/:id` overlaps another cluster: the
/// model-catalogs `GET /api/providers/:id/models` has the same three-segment
/// shape, and `server.js` registered that GET first.
pub fn options_share(path: &str) -> Option<String> {
    claim(&Method::OPTIONS, path)?.allow().map(str::to_string)
}

/// Segment view of `/api/<rest>`, one optional trailing slash removed. Express
/// matches literal segments case-insensitively and parameters as `[^/]+?`,
/// so an empty segment never matches.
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

fn tail(parts: &[&str], name: &str) -> bool {
    parts
        .last()
        .is_some_and(|part| part.eq_ignore_ascii_case(name))
}

pub fn claim(method: &Method, path: &str) -> Option<Route> {
    let parts = segments(path)?;
    if parts.len() == 2
        && parts[0].eq_ignore_ascii_case("v1")
        && parts[1].eq_ignore_ascii_case("providers")
    {
        return match method.as_str() {
            "GET" | "HEAD" => Some(Route::V1ProvidersGet),
            "OPTIONS" => Some(Route::V1ProvidersOptions),
            _ => None,
        };
    }
    if parts[0].eq_ignore_ascii_case("providers") {
        return match parts.len() {
            1 => match method.as_str() {
                "GET" | "HEAD" => Some(Route::CatalogGet),
                "OPTIONS" => Some(Route::CatalogOptions),
                "POST" => Some(Route::CreatePost),
                _ => None,
            },
            2 => {
                if parts[1].eq_ignore_ascii_case("stats") {
                    return match method.as_str() {
                        "GET" | "HEAD" => Some(Route::StatsGet),
                        "OPTIONS" => Some(Route::StatsOptions),
                        _ => None,
                    };
                }
                if parts[1].eq_ignore_ascii_case("import") {
                    return match method.as_str() {
                        "POST" => Some(Route::ImportPost),
                        "OPTIONS" => Some(Route::ImportOptions),
                        _ => None,
                    };
                }
                if parts[1].eq_ignore_ascii_case("local-cli") {
                    return match method.as_str() {
                        "GET" | "HEAD" => Some(Route::LocalCliGet),
                        "OPTIONS" => Some(Route::LocalCliOptions),
                        _ => None,
                    };
                }
                None
            }
            3 => match method.as_str() {
                "PATCH" => Some(Route::ProviderPatch),
                "DELETE" => Some(Route::ProviderDelete),
                "OPTIONS" => Some(Route::ProviderOptions),
                _ => None,
            },
            4 => {
                if parts[3].eq_ignore_ascii_case("probe") {
                    match method.as_str() {
                        "POST" => Some(Route::ProbePost),
                        "OPTIONS" => Some(Route::ProbeOptions),
                        _ => None,
                    }
                } else if parts[3].eq_ignore_ascii_case("reassign-sessions") {
                    match method.as_str() {
                        "POST" => Some(Route::ReassignPost),
                        "OPTIONS" => Some(Route::ReassignOptions),
                        _ => None,
                    }
                } else if parts[3].eq_ignore_ascii_case("relay-share") {
                    match method.as_str() {
                        "POST" => Some(Route::RelaySharePost),
                        "OPTIONS" => Some(Route::RelayShareOptions),
                        _ => None,
                    }
                } else if parts[3].eq_ignore_ascii_case("speedtest") {
                    match method.as_str() {
                        "POST" => Some(Route::SpeedtestPost),
                        "OPTIONS" => Some(Route::SpeedtestOptions),
                        _ => None,
                    }
                } else if parts[3].eq_ignore_ascii_case("sync-local") {
                    match method.as_str() {
                        "POST" => Some(Route::SyncLocalPost),
                        "OPTIONS" => Some(Route::SyncLocalOptions),
                        _ => None,
                    }
                } else if parts[3].eq_ignore_ascii_case("relay-import-code") && get_like(method) {
                    Some(Route::RelayImportCodeGet)
                } else if parts[3].eq_ignore_ascii_case("relay-import-code")
                    && method.as_str() == "OPTIONS"
                {
                    Some(Route::RelayImportCodeOptions)
                } else {
                    None
                }
            }
            5 if parts[3].eq_ignore_ascii_case("relay-models") && tail(&parts, "sync") => {
                match method.as_str() {
                    "POST" => Some(Route::RelayModelsSyncPost),
                    "OPTIONS" => Some(Route::RelayModelsSyncOptions),
                    _ => None,
                }
            }
            _ => None,
        };
    }
    if parts[0].eq_ignore_ascii_case("provider-relay-shares") {
        return match parts.len() {
            1 => match method.as_str() {
                "GET" | "HEAD" => Some(Route::RelaySharesGet),
                "OPTIONS" => Some(Route::RelaySharesOptions),
                _ => None,
            },
            2 => match method.as_str() {
                "DELETE" => Some(Route::RelayShareDelete),
                "OPTIONS" => Some(Route::RelayShareDeleteOptions),
                _ => None,
            },
            3 if tail(&parts, "code") && get_like(method) => Some(Route::RelayShareCodeGet),
            3 if tail(&parts, "code") && method.as_str() == "OPTIONS" => {
                Some(Route::RelayShareCodeOptions)
            }
            _ => None,
        };
    }
    if parts.len() == 1 && parts[0].eq_ignore_ascii_case("provider-defaults") {
        return match method.as_str() {
            "GET" | "HEAD" => Some(Route::DefaultsGet),
            "PUT" => Some(Route::DefaultsPut),
            "OPTIONS" => Some(Route::DefaultsOptions),
            _ => None,
        };
    }
    None
}

/// `decodeURIComponent` for one parameter; `None` is Express's 400.
fn decode(raw: &str) -> Option<String> {
    super::download::decode_uri_component(raw)
}

/// The `:appType`/`:id` of a `/api/providers/:appType/:id[/tail...]` path.
fn provider_params(path: &str) -> Option<(String, String)> {
    let parts = segments(path)?;
    if parts.len() < 3 || !parts[0].eq_ignore_ascii_case("providers") {
        return None;
    }
    Some((decode(parts[1])?, decode(parts[2])?))
}

fn relay_share_id(path: &str) -> Option<String> {
    let parts = segments(path)?;
    if parts.len() < 2 || !parts[0].eq_ignore_ascii_case("provider-relay-shares") {
        return None;
    }
    decode(parts[1])
}

/// `String(req.query.x || '')`.
fn query_text(ctx: &RequestCtx, name: &str) -> String {
    query_string(&query_value(&ctx.original_url, name))
}

/// `(req.query[name] || '').trim()`. `qs` turns repeated pairs and `name[...]`
/// forms into an array/object, which has no `trim`: the retired handler threw
/// and safeErrorHandler answered the internal_error DTO (the same rule as
/// `src/routes/file-transfer-host.js`'s `path` parameter).
fn query_trimmed(ctx: &RequestCtx, name: &str) -> Result<String, String> {
    match query_param(&ctx.original_url, name) {
        QueryParam::Missing => Ok(String::new()),
        QueryParam::Text(text) => Ok(js_trim(&text).to_string()),
        QueryParam::Other => Err(format!("req.query.{name}.trim is not a function")),
    }
}

fn succeeded(answer: &Value) -> bool {
    answer.get("ok") == Some(&Value::Bool(true))
}

/// `answer.error.message`, already sanitized by the host.
fn host_message(answer: &Value) -> String {
    answer
        .get("error")
        .and_then(|error| error.get("message"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

/// `{ ...result }` appended to an object whose first key is `ok: true`.
fn spread_result(answer: &Value) -> Value {
    let mut out = Map::new();
    out.insert("ok".into(), Value::Bool(true));
    if let Some(Value::Object(result)) = answer.get("result") {
        for (key, value) in result {
            out.insert(key.clone(), value.clone());
        }
    }
    Value::Object(out)
}

fn body_map(body: &Value) -> Option<&Map<String, Value>> {
    body.as_object()
}

/// The decode-400 body: the router failed the parameter before the handler ran.
fn bad_param(ctx: &RequestCtx) -> Response<Body> {
    express::error(ctx, 400, "Failed to decode param")
}

/// `GET|HEAD /api/providers`.
async fn catalog(app: &Arc<App>, ctx: &RequestCtx) -> Response<Body> {
    let app_type = match query_trimmed(ctx, "appType") {
        Ok(value) => value,
        Err(detail) => return express::error(ctx, 500, &detail),
    };
    let cli = match query_trimmed(ctx, "cli") {
        Ok(value) => value,
        Err(detail) => return express::error(ctx, 500, &detail),
    };
    let poll_only =
        matches!(query_param(&ctx.original_url, "poll"), QueryParam::Text(value) if value == "1");
    super::model_catalogs::provider_runtime::refresh_picker(app, &app_type, &cli, poll_only).await;
    super::standalone_catalog::handle(app, ctx, Some((app_type, cli))).await
}

/// `GET|HEAD /api/providers/stats`.
async fn stats(app: &Arc<App>, ctx: &RequestCtx) -> Response<Body> {
    let answer = records::call(app, json!({ "op": "usageStats" })).await;
    if !succeeded(&answer) {
        return express::json(
            ctx,
            500,
            &json!({
                "error": sanitize_public_text(
                    Some(&host_message(&answer)),
                    "provider stats failed"
                ),
            }),
            &[],
        );
    }
    let stats = answer.get("stats").cloned().unwrap_or(Value::Null);
    express::json(ctx, 200, &stats, &[])
}

/// `POST /api/providers/import`.
async fn import(app: &Arc<App>, ctx: &RequestCtx) -> Response<Body> {
    let _serialized = app.providers_write.lock().await;
    let answer = records::call(app, json!({ "op": "import" })).await;
    if succeeded(&answer) {
        return express::json(ctx, 200, &spread_result(&answer), &[]);
    }
    let error = answer.get("error");
    let dto = import_error_dto(
        error
            .and_then(|error| error.get("message"))
            .and_then(Value::as_str),
        error.and_then(|error| error.get("code")),
        error.and_then(|error| error.get("reason")),
    );
    express::json(ctx, 400, &dto, &[])
}

/// `POST /api/providers`.
async fn create(app: &Arc<App>, ctx: &RequestCtx, body: &Value) -> Response<Body> {
    let _serialized = app.providers_write.lock().await;
    let payload = match create_payload(body_map(body)) {
        Ok(payload) => payload,
        Err(message) => {
            return express::json(
                ctx,
                400,
                &json!({ "error": public_error(Some(&message), "provider create failed") }),
                &[],
            )
        }
    };
    let answer = records::call(
        app,
        json!({ "op": "create", "body": Value::Object(payload) }),
    )
    .await;
    if succeeded(&answer) {
        return express::json(ctx, 200, &spread_result(&answer), &[]);
    }
    express::json(
        ctx,
        400,
        &json!({
            "error": public_error(Some(&host_message(&answer)), "provider create failed"),
        }),
        &[],
    )
}

/// `PATCH /api/providers/:appType/:id`.
async fn update(app: &Arc<App>, ctx: &RequestCtx, body: &Value) -> Response<Body> {
    let _serialized = app.providers_write.lock().await;
    let Some((app_type, id)) = provider_params(&ctx.path) else {
        return bad_param(ctx);
    };
    if let Some(disabled) = body.get("disabled") {
        if !disabled.is_boolean() || !body_map(body).is_some_and(|map| map.len() == 1) {
            return express::error(ctx, 400, "expected only a boolean disabled flag");
        }
        let answer = records::call(
            app,
            json!({"op":"localLogin","appType":app_type,"id":id,"disabled":disabled}),
        )
        .await;
        if !succeeded(&answer) {
            return express::error(ctx, 400, "cannot update local login");
        }
        return express::json(ctx, 200, &json!({"ok":true,"disabled":disabled}), &[]);
    }
    let patch = match update_payload(body_map(body)) {
        Ok(patch) => patch,
        Err(message) => {
            return express::json(
                ctx,
                400,
                &json!({ "error": public_error(Some(&message), "provider update failed") }),
                &[],
            )
        }
    };
    let answer = records::call(
        app,
        json!({
            "op": "update",
            "appType": app_type,
            "id": id,
            "body": Value::Object(patch),
        }),
    )
    .await;
    if succeeded(&answer) {
        return express::json(ctx, 200, &json!({ "ok": true }), &[]);
    }
    express::json(
        ctx,
        400,
        &json!({
            "error": public_error(Some(&host_message(&answer)), "provider update failed"),
        }),
        &[],
    )
}

/// `DELETE /api/providers/:appType/:id`.
async fn delete(app: &Arc<App>, ctx: &RequestCtx) -> Response<Body> {
    let Some((app_type, id)) = provider_params(&ctx.path) else {
        return bad_param(ctx);
    };
    if !provider_registry::is_valid_app_type(&app_type) {
        return express::json(ctx, 400, &json!({"error":"invalid app type"}), &[]);
    }
    // The built-in terminal lane is the machine's own CLI login, not a route
    // this list owns. Official *account* lanes are deleted right here, like
    // any API-key route: the shared delete detaches references first, then
    // erases the account itself (`provider_sessions::delete`).
    if id == format!("{app_type}-official") {
        let message = if app_type == "claude" {
            "“同 Claude 终端”为内置线路，不能删除"
        } else {
            "“同 Codex 终端”为内置线路，不能删除"
        };
        return express::json(ctx, 400, &json!({"error":message}), &[]);
    }
    let force = matches!(
        query_text(ctx, "force").to_ascii_lowercase().as_str(),
        "1" | "true"
    );
    let app = Arc::clone(app);
    let result = tokio::spawn(async move { sessions::delete(&app, &app_type, &id, force).await })
        .await
        .unwrap_or_else(|_| Err("provider delete interrupted".into()));
    match result {
        Ok((status, response)) => express::json(ctx, status, &response, &[]),
        Err(error) => express::error(
            ctx,
            500,
            &public_error(Some(&error), "provider delete failed"),
        ),
    }
}

/// `POST /api/providers/:appType/:id/probe`.
async fn probe(app: &Arc<App>, ctx: &RequestCtx, body: &Value) -> Response<Body> {
    let Some((app_type, id)) = provider_params(&ctx.path) else {
        return bad_param(ctx);
    };
    let (status, response) = diagnostics::probe(app, &app_type, &id, body.get("candidates")).await;
    express::json(ctx, status, &response, &[])
}

/// `POST /api/providers/:appType/:id/reassign-sessions`.
async fn reassign(app: &Arc<App>, ctx: &RequestCtx, body: &Value) -> Response<Body> {
    let Some((raw_app_type, id)) = provider_params(&ctx.path) else {
        return bad_param(ctx);
    };
    let app_type = js_trim(&raw_app_type).to_string();
    if !provider_registry::is_valid_app_type(&app_type) {
        return express::json(ctx, 400, &json!({ "error": "invalid app type" }), &[]);
    }
    let object = body_map(body);
    let target = reassign_target_id(object.and_then(|object| object.get("targetProviderId")));
    let dry_run = reassign_dry_run(object);
    let app = Arc::clone(app);
    let result = tokio::spawn(async move {
        let target = target.as_deref().filter(|target| !target.is_empty());
        sessions::reassign(&app, &app_type, &id, target, dry_run).await
    })
    .await
    .unwrap_or_else(|_| Err("provider reassignment interrupted".into()));
    match result {
        Ok((status, response)) => express::json(ctx, status, &response, &[]),
        Err(error) => express::error(
            ctx,
            500,
            &public_error(Some(&error), "provider reassignment failed"),
        ),
    }
}

/// `POST /api/providers/:appType/:id/relay-share`.
async fn relay_share(app: &Arc<App>, ctx: &RequestCtx, body: &Value) -> Response<Body> {
    let _serialized = app.providers_write.lock().await;
    let Some((app_type, id)) = provider_params(&ctx.path) else {
        return bad_param(ctx);
    };
    let facts = share_call(
        app,
        json!({ "op": "relayShareFacts", "appType": app_type, "id": id }),
    )
    .await;
    if !succeeded(&facts) {
        return express::error(ctx, 500, "provider lookup failed");
    }
    let provider = facts.get("provider").filter(|value| truthy(value)).cloned();
    let Some(provider) = provider else {
        return express::json(ctx, 404, &json!({ "error": "provider not found" }), &[]);
    };
    let Some(urls) = relay_share_urls(
        &app_type,
        &id,
        body_map(body).and_then(|object| object.get("publicBaseUrl")),
    ) else {
        return express::json(
            ctx,
            400,
            &json!({ "error": "publicBaseUrl must be an http(s) URL" }),
            &[],
        );
    };
    let summary = facts.get("summary").cloned().unwrap_or_else(|| json!({}));
    let models = relay_models_of(Some(&summary));
    let Some(mode) = relay_share_mode(
        &app_type,
        body_map(body).and_then(|object| object.get("mode")),
    ) else {
        return express::json(
            ctx,
            400,
            &json!({ "error": "mode must be \"proxy\" or \"cli\"" }),
            &[],
        );
    };
    let provider_name = {
        let name = value_or_empty(provider.get("name"));
        if name.is_empty() {
            id.clone()
        } else {
            name
        }
    };
    let relay_name = format!("{provider_name} · 远程共享");
    let mut payload = Map::new();
    payload.insert("op".into(), json!("relayShareCreate"));
    payload.insert("appType".into(), json!(app_type));
    payload.insert("id".into(), json!(id));
    payload.insert("providerName".into(), json!(provider_name));
    payload.insert("publicBaseUrl".into(), json!(urls.base));
    payload.insert("relayBaseUrl".into(), json!(urls.relay_base_url));
    payload.insert("mode".into(), json!(mode));
    if let Some(token) = body_map(body).and_then(|object| object.get("token")) {
        payload.insert("token".into(), token.clone());
    }
    if let Some(label) = body_map(body).and_then(|object| object.get("label")) {
        payload.insert("label".into(), label.clone());
    }
    let answer = share_call(app, Value::Object(payload)).await;
    if succeeded(&answer) {
        let share = answer.get("share").cloned().unwrap_or(Value::Null);
        let credential = value_or_empty(answer.get("credential"));
        let share_id = value_or_empty(share.get("id"));
        let code = encode_relay_share_code(
            &relay_name,
            &app_type,
            &urls.relay_base_url,
            &models,
            &share_id,
            &credential,
            mode,
        );
        return express::json(
            ctx,
            200,
            &json!({
                "ok": true,
                "code": code,
                "baseUrl": urls.relay_base_url,
                "share": share,
            }),
            &[],
        );
    }
    if answer.get("code").and_then(Value::as_str) == Some("RELAY_TOKEN_INVALID") {
        return express::json(
            ctx,
            400,
            &json!({
                "error": "共享凭据必须为 8–128 位无空格 ASCII 字符",
                "code": "RELAY_TOKEN_INVALID",
            }),
            &[],
        );
    }
    express::json(
        ctx,
        400,
        &json!({
            "error": public_error(Some(&host_message(&answer)), "relay share create failed"),
        }),
        &[],
    )
}

/// `POST /api/providers/:appType/:id/relay-models/sync`.
async fn relay_models_sync(app: &Arc<App>, ctx: &RequestCtx) -> Response<Body> {
    let Some((app_type, id)) = provider_params(&ctx.path) else {
        return bad_param(ctx);
    };
    let result =
        super::model_catalogs::provider_runtime::sync_relay(app, &app_type, &id, true).await;
    let (status, body) =
        result.unwrap_or_else(|_| (500, json!({"ok":false,"reason":"relay_model_sync_failed"})));
    express::json(ctx, status, &body, &[])
}

/// `GET|HEAD /api/provider-relay-shares`.
async fn relay_shares(app: &Arc<App>, ctx: &RequestCtx) -> Response<Body> {
    let mut payload = Map::new();
    payload.insert("op".into(), json!("relaySharesList"));
    for name in ["appType", "providerId"] {
        if let Some(value) = query_json(&query_value(&ctx.original_url, name)) {
            payload.insert(name.into(), value);
        }
    }
    let answer = share_call(app, Value::Object(payload)).await;
    if !succeeded(&answer) {
        // The retired route passed the error to `next(error)`, whose terminal
        // safeErrorHandler answered the internal_error DTO.
        return express::error(ctx, 500, "relay share list failed");
    }
    let mut shares = answer
        .get("shares")
        .cloned()
        .unwrap_or_else(|| Value::Array(Vec::new()));
    let root = app.data_root.clone();
    let totals = tokio::task::spawn_blocking(move || {
        multicc_core::relay_usage::read_ledger(&root)
            .map(|ledger| {
                multicc_core::relay_usage::share_totals(&ledger, chrono::Local::now().date_naive())
            })
            .unwrap_or_default()
    })
    .await
    .unwrap_or_default();
    if let Some(list) = shares.as_array_mut() {
        for item in list {
            if let Some(obj) = item.as_object_mut() {
                let id = obj.get("id").and_then(Value::as_str).unwrap_or("");
                let t = totals.get(id).copied().unwrap_or_default();
                obj.insert("totalTokens".into(), json!(t.total_tokens));
                obj.insert("freshTokens".into(), json!(t.fresh_tokens));
                obj.insert("todayTokens".into(), json!(t.today_tokens));
                obj.insert("todayFreshTokens".into(), json!(t.today_fresh_tokens));
            }
        }
    }
    express::json(ctx, 200, &json!({ "shares": shares }), &[])
}

/// `req.query` as the JSON value qs built: a missing key stays absent.
fn query_json(value: &QueryValue) -> Option<Value> {
    match value {
        QueryValue::Missing => None,
        QueryValue::Text(text) => Some(Value::String(text.clone())),
        QueryValue::List(items) => Some(Value::Array(
            items
                .iter()
                .map(|item| query_json(item).unwrap_or(Value::Null))
                .collect(),
        )),
        QueryValue::Object => Some(json!({})),
    }
}

/// `DELETE /api/provider-relay-shares/:id`.
async fn relay_share_delete(app: &Arc<App>, ctx: &RequestCtx) -> Response<Body> {
    let _serialized = app.providers_write.lock().await;
    let Some(id) = relay_share_id(&ctx.path) else {
        return bad_param(ctx);
    };
    let answer = share_call(app, json!({ "op": "relayShareRevoke", "id": id })).await;
    if !succeeded(&answer) {
        return express::json(
            ctx,
            500,
            &json!({
                "error": public_error(Some(&host_message(&answer)), "relay share revoke failed"),
            }),
            &[],
        );
    }
    let share = answer.get("share").cloned().unwrap_or(Value::Null);
    if !truthy(&share) {
        return express::json(ctx, 404, &json!({ "error": "relay share not found" }), &[]);
    }
    express::json(ctx, 200, &json!({ "ok": true, "share": share }), &[])
}

/// `GET|HEAD /api/provider-relay-shares/:id/code`.
async fn relay_share_code(app: &Arc<App>, ctx: &RequestCtx) -> Response<Body> {
    let Some(id) = relay_share_id(&ctx.path) else {
        return bad_param(ctx);
    };
    let answer = share_call(app, json!({ "op": "relayShareCodeFacts", "id": id })).await;
    if !succeeded(&answer) {
        return express::json(
            ctx,
            500,
            &json!({
                "error": public_error(Some(&host_message(&answer)), "relay share copy failed"),
            }),
            &[],
        );
    }
    let found = answer.get("found").cloned().unwrap_or(Value::Null);
    if !found.is_object() {
        return express::json(
            ctx,
            500,
            &json!({
                "error": public_error(Some(&host_message(&answer)), "relay share copy failed"),
            }),
            &[],
        );
    }
    if found.get("ok") != Some(&Value::Bool(true)) {
        let code = found
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let (status, error) = match code.as_str() {
            "not_found" => (404, "relay share not found"),
            "revoked" => (410, "这条分享已撤销，无法再复制"),
            _ => (
                409,
                "这条分享创建于旧版本，凭据未留存，无法再复制；请新建一条",
            ),
        };
        // `res.json({ error, code: found.code })`: an absent code stays absent
        // (JSON.stringify drops undefined) while an explicit null is kept.
        let body = match found.get("code") {
            None => json!({ "error": error }),
            Some(code) => json!({ "error": error, "code": code }),
        };
        return express::json(ctx, status, &body, &[]);
    }
    let share = found.get("share").cloned().unwrap_or(Value::Null);
    let share_app_type = value_or_empty(share.get("appType"));
    let share_provider_id = value_or_empty(share.get("providerId"));
    let (name, summary) = if share_app_type == "agy" {
        let home = std::env::var_os("MULTICC_AGY_ACCOUNTS_HOME")
            .filter(|v| !v.is_empty())
            .or_else(|| std::env::var_os("HOME").filter(|v| !v.is_empty()))
            .or_else(|| std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
            .map(std::path::PathBuf::from);
        let Some(label) = home.as_deref().and_then(|h| {
            multicc_core::agy_accounts::get_local_account_label(h, &share_provider_id)
        }) else {
            return express::json(
                ctx,
                404,
                &json!({ "error": "对应的反重力账号已不存在" }),
                &[],
            );
        };
        (label, json!({}))
    } else {
        let provider = answer
            .get("provider")
            .filter(|value| truthy(value))
            .cloned();
        let Some(provider) = provider else {
            return express::json(ctx, 404, &json!({ "error": "provider not found" }), &[]);
        };
        let summary = answer.get("summary").cloned().unwrap_or_else(|| json!({}));
        let name = {
            let name = value_or_empty(provider.get("name"));
            if name.is_empty() {
                share_provider_id.clone()
            } else {
                name
            }
        };
        (name, summary)
    };
    let relay_name = if share_app_type == "agy" {
        format!("{name} · 反重力共享")
    } else {
        format!("{name} · 远程共享")
    };
    let base_url = value_or_empty(share.get("relayBaseUrl"));
    let code = encode_relay_share_code(
        &relay_name,
        &share_app_type,
        &base_url,
        &relay_models_of(Some(&summary)),
        &value_or_empty(share.get("id")),
        &value_or_empty(found.get("credential")),
        stored_relay_mode(&share_app_type, share.get("mode")),
    );
    express::json(
        ctx,
        200,
        &json!({ "ok": true, "code": code, "baseUrl": base_url, "share": share }),
        &[],
    )
}

/// `GET|HEAD /api/providers/:appType/:id/relay-import-code`.
async fn relay_import_code(app: &Arc<App>, ctx: &RequestCtx) -> Response<Body> {
    let Some((app_type, id)) = provider_params(&ctx.path) else {
        return bad_param(ctx);
    };
    let answer = records::call(
        app,
        json!({ "op": "relayImportFacts", "appType": app_type, "id": id }),
    )
    .await;
    if !succeeded(&answer) {
        return express::error(ctx, 500, "provider lookup failed");
    }
    let provider = answer
        .get("provider")
        .filter(|value| truthy(value))
        .cloned();
    let Some(provider) = provider else {
        return express::json(ctx, 404, &json!({ "error": "provider not found" }), &[]);
    };
    let summary = answer.get("summary").cloned().unwrap_or_else(|| json!({}));
    let token = answer.get("token").cloned().unwrap_or(Value::Null);
    let route = relay_route_from_base_url(summary.get("baseUrl"));
    let credential = provider_registry::parse_credential(Some(&token));
    let route_matches = route.as_ref().is_some_and(|route| {
        route.get("appType").and_then(Value::as_str) == Some(app_type.as_str())
    });
    let (Some(route), Some((relay_share_id_value, _))) = (route, credential) else {
        return not_relay_import(ctx);
    };
    if !route_matches {
        return not_relay_import(ctx);
    }
    let name = {
        let name = value_or_empty(provider.get("name"));
        if name.is_empty() {
            let summary_name = value_or_empty(summary.get("name"));
            if summary_name.is_empty() {
                id
            } else {
                summary_name
            }
        } else {
            name
        }
    };
    let url = value_or_empty(route.get("url"));
    // 复制原始导入信息：按这条线路实际启用的方式重编码，接收方不用再猜。
    let mode = if summary.get("cliRelay") == Some(&Value::Bool(true)) {
        "cli"
    } else {
        "proxy"
    };
    let code = encode_relay_share_code(
        &name,
        &app_type,
        &url,
        &relay_models_of(Some(&summary)),
        &relay_share_id_value,
        &js_string(&token),
        mode,
    );
    express::json(
        ctx,
        200,
        &json!({ "ok": true, "code": code, "baseUrl": url }),
        &[],
    )
}

fn not_relay_import(ctx: &RequestCtx) -> Response<Body> {
    express::json(
        ctx,
        400,
        &json!({ "error": "这不是通过分享码导入的借道线路", "code": "not_relay_import" }),
        &[],
    )
}

/// `GET|HEAD /api/provider-defaults`.
async fn defaults_get(app: &Arc<App>, ctx: &RequestCtx) -> Response<Body> {
    let answer = records::call(app, json!({ "op": "defaultsGet" })).await;
    if !succeeded(&answer) {
        return express::error(ctx, 500, "provider defaults unavailable");
    }
    let defaults = answer.get("defaults").cloned().unwrap_or(Value::Null);
    express::json(ctx, 200, &defaults, &[])
}

/// `PUT /api/provider-defaults`.
async fn defaults_put(app: &Arc<App>, ctx: &RequestCtx, body: &Value) -> Response<Body> {
    let _serialized = app.providers_write.lock().await;
    let mut next = Map::new();
    let vendors: Vec<String> = provider_registry::VENDOR_NATIVE_CLIS
        .iter()
        .map(|cli| (*cli).to_string())
        .collect();
    for (cli, raw) in defaults_updates(body_map(body)) {
        let normalized =
            records::call(app, json!({ "op": "normalizeId", "cli": cli, "id": raw })).await;
        if !succeeded(&normalized) {
            return express::error(ctx, 500, "provider defaults unavailable");
        }
        if normalized["disabled"] == true {
            return express::json(ctx, 400, &invalid_defaults_error(&cli), &[]);
        }
        let id = match normalized.get("id") {
            None | Some(Value::Null) => None,
            Some(Value::String(text)) => Some(text.clone()),
            // The host may hand back any JSON value; `String(id)` is the legacy
            // coercion every later rule used.
            Some(other) => Some(js_string(other)),
        };
        let value = match provider_id_step(
            Some(&cli),
            id,
            &vendors,
            provider_registry::NATIVE_VENDOR_SUFFIX,
            provider_registry::NATIVE_OPENCODE_PREFIX,
        ) {
            ProviderIdStep::Empty => Value::Null,
            ProviderIdStep::Rejected => {
                return express::json(ctx, 400, &invalid_defaults_error(&cli), &[]);
            }
            ProviderIdStep::Native(id) => Value::String(id),
            ProviderIdStep::Lookup { pool, id } => {
                let answer = records::call(
                    app,
                    json!({ "op": "providerSummary", "appType": pool, "id": id.clone() }),
                )
                .await;
                if !succeeded(&answer) {
                    return express::error(ctx, 500, "provider defaults unavailable");
                }
                let facts = provider_cli_facts_from_json(answer.get("summary"));
                let validated = finish_provider_lookup(Some(&cli), &id, facts.as_ref());
                if !validated.ok {
                    return express::json(ctx, 400, &invalid_defaults_error(&cli), &[]);
                }
                Value::String(validated.value.unwrap_or(id))
            }
        };
        next.insert(cli, value);
    }
    let answer = records::call(
        app,
        json!({ "op": "defaultsPersist", "next": Value::Object(next) }),
    )
    .await;
    if !succeeded(&answer) {
        return express::error(ctx, 500, "provider defaults unavailable");
    }
    let defaults = answer.get("defaults").cloned().unwrap_or(Value::Null);
    express::json(ctx, 200, &json!({ "ok": true, "defaults": defaults }), &[])
}

/// `POST /api/providers/:appType/:id/speedtest`.
async fn speedtest(app: &Arc<App>, ctx: &RequestCtx) -> Response<Body> {
    let Some((app_type, id)) = provider_params(&ctx.path) else {
        return bad_param(ctx);
    };
    let (status, response) = diagnostics::speedtest(app, &app_type, &id).await;
    express::json(ctx, status, &response, &[])
}

fn cli_relay_speedtest_result(probe: &Value, ms: i64, kind: &str) -> Value {
    let ok = probe.get("ok") == Some(&Value::Bool(true));
    let cli_available = probe.get("cliAvailable") != Some(&Value::Bool(false));
    if ok && cli_available {
        return json!({
            "ok": true,
            "ms": ms,
            "status": 200,
            "model": "remote-cli",
            "cliRelay": true,
            "cliAvailable": true,
        });
    }
    let cli_name = if kind == "codex" { "Codex" } else { "Claude" };
    let error = if ok && !cli_available {
        format!("远端 Host 连通，但未检测到可用的 {cli_name} CLI")
    } else {
        probe
            .get("error")
            .and_then(Value::as_str)
            .filter(|text| !text.trim().is_empty())
            .unwrap_or("远程 CLI 探测失败")
            .to_string()
    };
    let mut out = json!({
        "ok": false,
        "ms": ms,
        "model": "remote-cli",
        "cliRelay": true,
        "cliAvailable": ok && cli_available,
        "error": error,
    });
    if let Some(status) = probe.get("status").and_then(Value::as_u64) {
        out["status"] = json!(status);
    }
    out
}

/// `GET|HEAD /api/v1/providers`: Node's `listProviders` filter through one host
/// operation, [`to_provider_dto`] and the API metadata envelope here.
async fn v1_providers(app: &Arc<App>, ctx: &RequestCtx) -> Response<Body> {
    // The retired route was `String(req.query.appType || '').trim()`: a repeated
    // pair stringifies as `claude,codex`, and `appType[]=claude` as `claude`.
    let app_type = js_trim(&query_text(ctx, "appType")).to_string();
    let mut payload = json!({ "op": "v1Providers" });
    if app_type == "claude" || app_type == "codex" {
        payload["appType"] = Value::String(app_type);
    }
    let answer = records::call(app, payload).await;
    if !succeeded(&answer) {
        // `listProviders` throwing used to reach safeErrorHandler as a 500.
        let message = host_message(&answer);
        return express::error(
            ctx,
            500,
            &if message.is_empty() {
                "provider list failed".to_string()
            } else {
                message
            },
        );
    }
    let empty = Vec::new();
    let items = answer
        .get("providers")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let mut list = Vec::with_capacity(items.len());
    for item in items {
        match to_provider_dto(item) {
            Ok(dto) => list.push(dto),
            Err(detail) => return express::error(ctx, 500, &detail),
        }
    }
    let count = list.len();
    let mut body = Map::new();
    body.insert("providers".into(), Value::Array(list));
    body.insert("count".into(), Value::from(count));
    let meta = api_meta(body, &ctx.ids.0, &ctx.ids.1);
    express::json(ctx, 200, &meta, &[])
}

fn merged_local_sync_records(
    root: &std::path::Path,
    home: &std::path::Path,
    store: Option<&Value>,
) -> Vec<Value> {
    let mut records = local_cli_sync::records_from_store(store);
    if let Ok(catalog) = multicc_core::provider_catalog::list(root, home, "") {
        for item in catalog {
            let id = item.get("id").and_then(Value::as_str).unwrap_or_default();
            let app_type = item
                .get("appType")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if id.is_empty() || app_type.is_empty() {
                continue;
            }
            let exists = records.iter().any(|existing| {
                existing.get("id").and_then(Value::as_str) == Some(id)
                    && existing.get("appType").and_then(Value::as_str) == Some(app_type)
            });
            if !exists {
                records.push(item);
            }
        }
    }
    records
}

/// Answers one claimed route.
/// `GET|HEAD /api/providers/local-cli`: which provider the user's own
/// terminal currently points at. Never returns credentials.
async fn local_cli(app: &Arc<App>, ctx: &RequestCtx) -> Response<Body> {
    let root = app.data_root.clone();
    let home = app.home_dir.clone();
    let answered = tokio::task::spawn_blocking(move || {
        let store = multicc_core::provider_store::read(&root.join("providers.json"))
            .ok()
            .flatten();
        let records = merged_local_sync_records(&root, &home, store.as_ref());
        let paths = local_cli_sync::paths_from_env(&home);
        local_cli_sync::local_state_in(&root, &paths, &records)
    })
    .await;
    match answered {
        Ok(value) => express::json(ctx, 200, &value, &[]),
        Err(_) => express::error(ctx, 500, "native route panicked"),
    }
}

/// `POST /api/providers/:appType/:id/sync-local`: merge one provider into the
/// user's own local CLI config (`claude`, `codex`, `opencode`, `zcode`, `kimi`).
async fn sync_local(app: &Arc<App>, ctx: &RequestCtx, body: &Value) -> Response<Body> {
    let Some((app_type, id)) = provider_params(&ctx.path) else {
        return bad_param(ctx);
    };
    if !matches!(app_type.as_str(), "claude" | "codex") {
        return express::json(
            ctx,
            404,
            &json!({ "error": "供应商不存在", "code": "PROVIDER_NOT_FOUND" }),
            &[],
        );
    }
    let target_cli = body
        .get("targetCli")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let via_local_proxy = body.get("viaLocalProxy").and_then(Value::as_bool) == Some(true);
    let reset = body.get("reset").and_then(Value::as_bool) == Some(true);
    let proxy_port = Some(app.public_port());
    let _serialized = app.providers_write.lock().await;
    let root = app.data_root.clone();
    let home = app.home_dir.clone();
    let task_type = app_type.clone();
    let task_id = id.clone();
    let answered = tokio::task::spawn_blocking(move || {
        let store =
            multicc_core::provider_store::read(&root.join("providers.json")).map_err(|_| {
                local_cli_sync::SyncError::new(500, "PROVIDERS_READ_FAILED", "读取供应商存储失败")
            })?;
        let records = merged_local_sync_records(&root, &home, store.as_ref());
        let paths = local_cli_sync::paths_from_env(&home);
        local_cli_sync::sync(&local_cli_sync::SyncRequest {
            data_root: &root,
            paths: &paths,
            records: &records,
            app_type: &task_type,
            provider_id: &task_id,
            target_cli: target_cli.as_deref(),
            via_local_proxy,
            reset,
            local_proxy_port: proxy_port,
        })
    })
    .await;
    match answered {
        Ok(Ok(report)) => express::json(
            ctx,
            200,
            &json!({
                "ok": true,
                "appType": app_type,
                "targetCli": report.target_cli,
                "mode": report.mode,
                "providerId": id,
                "files": report
                    .files
                    .iter()
                    .map(|path| path.to_string_lossy().into_owned())
                    .collect::<Vec<String>>(),
                "backupDir": report
                    .backup_dir
                    .map(|path| path.to_string_lossy().into_owned()),
                "changed": report.changed,
            }),
            &[],
        ),
        Ok(Err(error)) => express::json(
            ctx,
            error.status,
            &json!({ "error": error.message, "code": error.code }),
            &[],
        ),
        Err(_) => express::error(ctx, 500, "native route panicked"),
    }
}

pub async fn handle(
    app: &Arc<App>,
    route: Route,
    ctx: &RequestCtx,
    body: &Value,
) -> Response<Body> {
    match route {
        Route::CatalogOptions
        | Route::StatsOptions
        | Route::ImportOptions
        | Route::ProviderOptions
        | Route::ProbeOptions
        | Route::ReassignOptions
        | Route::RelayShareOptions
        | Route::RelayModelsSyncOptions
        | Route::RelayImportCodeOptions
        | Route::RelaySharesOptions
        | Route::RelayShareDeleteOptions
        | Route::RelayShareCodeOptions
        | Route::DefaultsOptions
        | Route::SpeedtestOptions
        | Route::V1ProvidersOptions
        | Route::LocalCliOptions
        | Route::SyncLocalOptions => super::options(ctx, route.allow().unwrap_or_default()),
        Route::CatalogGet => catalog(app, ctx).await,
        Route::StatsGet => stats(app, ctx).await,
        Route::ImportPost => import(app, ctx).await,
        Route::CreatePost => create(app, ctx, body).await,
        Route::ProviderPatch => update(app, ctx, body).await,
        Route::ProviderDelete => delete(app, ctx).await,
        Route::ProbePost => probe(app, ctx, body).await,
        Route::ReassignPost => reassign(app, ctx, body).await,
        Route::RelaySharePost => relay_share(app, ctx, body).await,
        Route::RelayModelsSyncPost => relay_models_sync(app, ctx).await,
        Route::RelayImportCodeGet => relay_import_code(app, ctx).await,
        Route::RelaySharesGet => relay_shares(app, ctx).await,
        Route::RelayShareDelete => relay_share_delete(app, ctx).await,
        Route::RelayShareCodeGet => relay_share_code(app, ctx).await,
        Route::LocalCliGet => local_cli(app, ctx).await,
        Route::SyncLocalPost => sync_local(app, ctx, body).await,
        Route::DefaultsGet => defaults_get(app, ctx).await,
        Route::DefaultsPut => defaults_put(app, ctx, body).await,
        Route::SpeedtestPost => speedtest(app, ctx).await,
        Route::V1ProvidersGet => v1_providers(app, ctx).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claims_match_the_retired_express_routes() {
        assert_eq!(
            claim(&Method::GET, "/api/providers"),
            Some(Route::CatalogGet)
        );
        assert_eq!(
            claim(&Method::HEAD, "/api/Providers/"),
            Some(Route::CatalogGet)
        );
        assert_eq!(
            claim(&Method::POST, "/api/providers"),
            Some(Route::CreatePost)
        );
        assert_eq!(
            claim(&Method::OPTIONS, "/api/providers"),
            Some(Route::CatalogOptions)
        );
        assert_eq!(
            claim(&Method::GET, "/api/providers/stats"),
            Some(Route::StatsGet)
        );
        assert_eq!(
            claim(&Method::POST, "/api/providers/import"),
            Some(Route::ImportPost)
        );
        assert_eq!(
            claim(&Method::PATCH, "/api/providers/claude/work-1"),
            Some(Route::ProviderPatch)
        );
        assert_eq!(
            claim(&Method::DELETE, "/api/providers/claude/work-1"),
            Some(Route::ProviderDelete)
        );
        assert_eq!(
            claim(&Method::OPTIONS, "/api/providers/claude/work-1"),
            Some(Route::ProviderOptions)
        );
        // PATCH/DELETE are the only methods on the two-parameter path.
        assert_eq!(claim(&Method::GET, "/api/providers/claude/work-1"), None);
        assert_eq!(claim(&Method::POST, "/api/providers/claude/work-1"), None);
        assert_eq!(
            claim(&Method::POST, "/api/providers/claude/work-1/probe"),
            Some(Route::ProbePost)
        );
        // speedtest buffers one JSON answer; it is claimed for POST/OPTIONS.
        assert_eq!(
            claim(&Method::GET, "/api/providers/local-cli"),
            Some(Route::LocalCliGet)
        );
        assert_eq!(
            claim(&Method::HEAD, "/api/Providers/local-cli"),
            Some(Route::LocalCliGet)
        );
        assert_eq!(
            claim(&Method::OPTIONS, "/api/providers/local-cli"),
            Some(Route::LocalCliOptions)
        );
        assert_eq!(claim(&Method::POST, "/api/providers/local-cli"), None);
        assert_eq!(
            claim(&Method::POST, "/api/providers/claude/work-1/sync-local"),
            Some(Route::SyncLocalPost)
        );
        assert_eq!(
            claim(&Method::OPTIONS, "/api/providers/claude/work-1/sync-local"),
            Some(Route::SyncLocalOptions)
        );
        for method in ["GET", "HEAD", "PATCH", "DELETE"] {
            let method = Method::from_bytes(method.as_bytes()).unwrap();
            assert_eq!(
                claim(&method, "/api/providers/claude/work-1/sync-local"),
                None
            );
        }
        assert_eq!(
            claim(&Method::POST, "/api/providers/claude/work-1/speedtest"),
            Some(Route::SpeedtestPost)
        );
        assert_eq!(
            claim(&Method::OPTIONS, "/api/providers/claude/work-1/speedtest"),
            Some(Route::SpeedtestOptions)
        );
        for method in ["GET", "HEAD"] {
            let method = Method::from_bytes(method.as_bytes()).unwrap();
            assert_eq!(
                claim(&method, "/api/providers/claude/work-1/speedtest"),
                None
            );
        }
        assert_eq!(
            claim(
                &Method::POST,
                "/api/providers/claude/work-1/reassign-sessions"
            ),
            Some(Route::ReassignPost)
        );
        assert_eq!(
            claim(&Method::POST, "/api/providers/claude/work-1/relay-share"),
            Some(Route::RelaySharePost)
        );
        assert_eq!(
            claim(
                &Method::POST,
                "/api/providers/claude/work-1/relay-models/sync"
            ),
            Some(Route::RelayModelsSyncPost)
        );
        assert_eq!(
            claim(
                &Method::GET,
                "/api/providers/claude/work-1/relay-import-code"
            ),
            Some(Route::RelayImportCodeGet)
        );
        assert_eq!(
            claim(&Method::GET, "/api/provider-relay-shares"),
            Some(Route::RelaySharesGet)
        );
        assert_eq!(
            claim(&Method::DELETE, "/api/provider-relay-shares/share-1"),
            Some(Route::RelayShareDelete)
        );
        assert_eq!(
            claim(&Method::GET, "/api/provider-relay-shares/share-1/code"),
            Some(Route::RelayShareCodeGet)
        );
        assert_eq!(
            claim(&Method::GET, "/api/provider-defaults"),
            Some(Route::DefaultsGet)
        );
        assert_eq!(
            claim(&Method::PUT, "/api/provider-defaults"),
            Some(Route::DefaultsPut)
        );
        assert_eq!(
            claim(&Method::OPTIONS, "/api/provider-defaults"),
            Some(Route::DefaultsOptions)
        );
    }

    #[test]
    fn unmatched_shapes_stay_with_node() {
        assert_eq!(claim(&Method::GET, "/api/providers/limit-history"), None);
        assert_eq!(claim(&Method::GET, "/api/providers/balances"), None);
        assert_eq!(
            claim(&Method::GET, "/api/providers/claude/work-1/balance"),
            None
        );
        assert_eq!(
            claim(&Method::POST, "/api/providers/claude/work-1/models"),
            None
        );
        assert_eq!(
            claim(&Method::GET, "/api/providers/claude/work-1/models"),
            None
        );
        assert_eq!(claim(&Method::GET, "/api/providers//"), None);
        assert_eq!(claim(&Method::GET, "/api/providers/claude//"), None);
        assert_eq!(claim(&Method::GET, "/API/providers"), None);
    }

    #[test]
    fn params_are_decoded_and_keep_their_case() {
        assert_eq!(
            provider_params("/api/providers/Claude/Work%201"),
            Some(("Claude".to_string(), "Work 1".to_string()))
        );
        assert_eq!(
            provider_params("/api/providers/claude/a%2Fb/probe"),
            Some(("claude".to_string(), "a/b".to_string()))
        );
        // A malformed escape is Express's 400, not a literal parameter.
        assert_eq!(provider_params("/api/providers/claude/%E0%A4%A"), None);
        assert_eq!(
            relay_share_id("/api/provider-relay-shares/Sh%20are/code"),
            Some("Sh are".to_string())
        );
    }

    #[test]
    fn query_values_keep_the_qs_shape() {
        let value = query_value(
            "/api/provider-relay-shares?appType=claude&appType=codex",
            "appType",
        );
        assert_eq!(query_json(&value), Some(json!(["claude", "codex"])));
        assert_eq!(query_json(&query_value("/x", "appType")), None);
    }

    #[test]
    fn cli_relay_speedtest_maps_ok_missing_cli_and_auth_errors() {
        let ok =
            cli_relay_speedtest_result(&json!({ "ok": true, "cliAvailable": true }), 42, "claude");
        assert_eq!(ok["ok"], json!(true));
        assert_eq!(ok["ms"], json!(42));
        assert_eq!(ok["status"], json!(200));
        assert_eq!(ok["cliRelay"], json!(true));

        let missing =
            cli_relay_speedtest_result(&json!({ "ok": true, "cliAvailable": false }), 55, "codex");
        assert_eq!(missing["ok"], json!(false));
        assert!(missing["error"].as_str().unwrap().contains("Codex"));

        let rejected = cli_relay_speedtest_result(
            &json!({ "ok": false, "status": 401, "error": "分享码已被撤销或无效，请向出借方重新获取" }),
            18,
            "claude",
        );
        assert_eq!(rejected["ok"], json!(false));
        assert_eq!(rejected["status"], json!(401));
        assert!(rejected["error"].as_str().unwrap().contains("撤销"));
    }
}

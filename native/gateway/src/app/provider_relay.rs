//! Shared scoped admission and read-only relay model surfaces. The native
//! entry points use the relay share store and the provider catalog snapshots.

use axum::body::Body;
use axum::http::{Method, Response};
use multicc_core::http_gate::{self, query_value, QueryValue};
use multicc_core::js::serde::{js_string, truthy};
use multicc_core::js::string::js_trim;
use multicc_core::provider_registry::relay_models_of;
use multicc_core::relay_model_catalog::{normalize_models, revision};
use multicc_core::relay_usage::{self, RelayShareMeta, RelayUsageContext, RelayUsageDelta};
use multicc_core::{http_entry, js::JsString};
use serde_json::{json, Map, Value};
#[cfg(test)]
use sha2::{Digest, Sha256};

use super::App;
use crate::app::express::{self, RequestCtx};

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

/// Result of scoped relay or normal gateway admission.
#[derive(Clone, Debug)]
pub struct Admission {
    pub headers: Vec<(String, String)>,
    pub share: Option<RelayShareMeta>,
}

/// Admit a relay request with the same scoped store that issues and revokes
/// its credential. Call this once, before the body is read or a WS upgrades.
pub async fn admission_native(
    app: &App,
    ctx: &RequestCtx,
    peer: &str,
) -> Result<Admission, Box<Response<Body>>> {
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
            return Ok(Admission {
                headers: vec![("Set-Cookie".into(), cookie)],
                share: None,
            });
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
                return Ok(Admission {
                    headers: Vec::new(),
                    share: RelayShareMeta::from_authorize_verdict(&verdict),
                });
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
        None => Ok(Admission {
            headers: Vec::new(),
            share: None,
        }),
        Some(refusal) => Err(Box::new(refusal)),
    }
}

pub(crate) async fn admission_for_app(
    app: &App,
    ctx: &RequestCtx,
    peer: &str,
) -> Result<Admission, Box<Response<Body>>> {
    if !app.auth.has_local() {
        return Err(Box::new(super::auth_runtime_unavailable()));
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

const MAX_INFERENCE_BODY_BYTES: usize = multicc_cpr::payload_prune::HARD_READ_LIMIT_BYTES;
const INFERENCE_CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const INFERENCE_HEADERS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum InferenceLane {
    ClaudeAux,
    ClaudeRemote,
    ClaudeCliRelay,
    Codex,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct InferenceRoute<'a> {
    lane: InferenceLane,
    raw_id: &'a str,
    tail: &'a str,
}

/// 解析无 Node 推理代理路径：
/// - `/claude-proxy/<providerId>/(aux|remote|cli-relay)/<tail...>`
///   (`/remote/models`、`/remote/quota`、`/remote/cli-turn`、`/remote/cli-ping` 由其它路由接管)
/// - `/codex-proxy/<providerId>/<tail...>`
///   (`/models`、`/quota`、`/cli-ping`、`/cli-turn` 由其它路由接管)
fn parse_inference_path(path: &str) -> Option<InferenceRoute<'_>> {
    let trimmed = path.strip_prefix('/')?;
    let (prefix, rest) = trimmed.split_once('/')?;
    if prefix.eq_ignore_ascii_case("claude-proxy") {
        let (raw_id, after_id) = rest.split_once('/')?;
        if raw_id.is_empty() {
            return None;
        }
        let (segment, tail) = match after_id.split_once('/') {
            Some((seg, tail)) => (seg, tail),
            None => (after_id, ""),
        };
        let lane = if segment.eq_ignore_ascii_case("remote") {
            InferenceLane::ClaudeRemote
        } else if segment.eq_ignore_ascii_case("aux") {
            InferenceLane::ClaudeAux
        } else if segment.eq_ignore_ascii_case("cli-relay") {
            InferenceLane::ClaudeCliRelay
        } else {
            return None;
        };
        let tail_clean = tail.trim_end_matches('/');
        if lane == InferenceLane::ClaudeRemote
            && (tail_clean.eq_ignore_ascii_case("models")
                || tail_clean.eq_ignore_ascii_case("quota")
                || tail_clean.eq_ignore_ascii_case("cli-turn")
                || tail_clean.eq_ignore_ascii_case("cli-ping"))
        {
            return None;
        }
        return Some(InferenceRoute { lane, raw_id, tail });
    }
    if prefix.eq_ignore_ascii_case("codex-proxy") {
        let (raw_id, tail) = rest.split_once('/')?;
        if raw_id.is_empty() {
            return None;
        }
        let tail_clean = tail.trim_end_matches('/');
        if tail_clean.is_empty()
            || tail_clean.eq_ignore_ascii_case("models")
            || tail_clean.eq_ignore_ascii_case("quota")
            || tail_clean.eq_ignore_ascii_case("cli-ping")
            || tail_clean.eq_ignore_ascii_case("cli-turn")
            || tail_clean.eq_ignore_ascii_case("voice/transcribe")
        {
            return None;
        }
        return Some(InferenceRoute {
            lane: InferenceLane::Codex,
            raw_id,
            tail,
        });
    }
    None
}

pub fn claims_inference(path: &str) -> bool {
    parse_inference_path(path).is_some()
}

fn settings_config_object(record: &Value) -> Value {
    match record.get("settingsConfig") {
        Some(Value::String(raw)) => serde_json::from_str(raw).unwrap_or_else(|_| json!({})),
        Some(Value::Object(_)) => record["settingsConfig"].clone(),
        _ => json!({}),
    }
}

fn pick_non_empty_str(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn claude_custom_upstream_config(
    record: &Value,
) -> (Option<String>, Option<String>, Option<String>) {
    let cfg = settings_config_object(record);
    let env = cfg.get("env").and_then(Value::as_object);
    let base_url = pick_non_empty_str(env.and_then(|e| e.get("ANTHROPIC_BASE_URL")))
        .or_else(|| pick_non_empty_str(record.get("baseUrl")));
    let auth_token = pick_non_empty_str(env.and_then(|e| e.get("ANTHROPIC_AUTH_TOKEN")))
        .or_else(|| pick_non_empty_str(record.get("authToken")));
    let api_key = pick_non_empty_str(env.and_then(|e| e.get("ANTHROPIC_API_KEY")))
        .or_else(|| pick_non_empty_str(record.get("apiKey")));
    (base_url, auth_token, api_key)
}

fn unquote_toml_string(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = rest.chars();
        while let Some(ch) = chars.next() {
            match ch {
                '\\' => {
                    if let Some(next) = chars.next() {
                        out.push(next);
                    }
                }
                '"' => return Some(out),
                other => out.push(other),
            }
        }
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('\'') {
        let end = rest.find('\'')?;
        return Some(rest[..end].to_owned());
    }
    let bare = trimmed.split('#').next().unwrap_or("").trim();
    (!bare.is_empty()).then(|| bare.to_owned())
}

fn extract_toml_codex_base_url(toml_str: &str) -> Option<String> {
    let mut selected_provider: Option<String> = None;
    let mut current_section: Option<String> = None;
    let mut root_base_url: Option<String> = None;
    let mut provider_urls: Vec<(String, String)> = Vec::new();

    for raw_line in toml_str.lines() {
        let line = raw_line.trim().trim_start_matches('\u{feff}');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(section_inner) = line
            .strip_prefix('[')
            .and_then(|s| s.split('#').next())
            .map(str::trim)
            .and_then(|s| s.strip_suffix(']'))
        {
            let section = section_inner.trim();
            if let Some(rest) = section.strip_prefix("model_providers.") {
                let name = rest.trim().trim_matches('"').trim_matches('\'');
                current_section = Some(name.to_owned());
            } else {
                current_section = Some(String::new());
            }
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let Some(val) = unquote_toml_string(v) else {
            continue;
        };
        if val.is_empty() {
            continue;
        }
        match current_section.as_deref() {
            None => {
                if key == "model_provider" {
                    selected_provider = Some(val);
                } else if key == "base_url" {
                    root_base_url = Some(val);
                }
            }
            Some(section_name) if !section_name.is_empty() && key == "base_url" => {
                provider_urls.push((section_name.to_owned(), val));
            }
            _ => {}
        }
    }

    if let Some(selected) = selected_provider.as_deref() {
        if let Some((_, url)) = provider_urls.iter().find(|(name, _)| name == selected) {
            return Some(url.clone());
        }
    }
    provider_urls
        .into_iter()
        .next()
        .map(|(_, url)| url)
        .or(root_base_url)
}

fn codex_custom_upstream_config(record: &Value) -> (Option<String>, Option<String>) {
    let cfg = settings_config_object(record);
    let target = cfg.get("proxyTarget");
    let auth = cfg.get("auth");
    let env = cfg.get("env");

    let base_url = pick_non_empty_str(target.and_then(|t| t.get("baseUrl")))
        .or_else(|| {
            cfg.get("config")
                .and_then(Value::as_str)
                .and_then(extract_toml_codex_base_url)
        })
        .or_else(|| pick_non_empty_str(record.get("baseUrl")))
        .or_else(|| pick_non_empty_str(env.and_then(|e| e.get("OPENAI_BASE_URL"))));

    let api_key = pick_non_empty_str(target.and_then(|t| t.get("apiKey")))
        .or_else(|| pick_non_empty_str(auth.and_then(|a| a.get("OPENAI_API_KEY"))))
        .or_else(|| {
            pick_non_empty_str(
                auth.and_then(|a| a.get("tokens"))
                    .and_then(|t| t.get("access_token")),
            )
        })
        .or_else(|| pick_non_empty_str(record.get("apiKey")))
        .or_else(|| pick_non_empty_str(record.get("authToken")))
        .or_else(|| pick_non_empty_str(env.and_then(|e| e.get("OPENAI_API_KEY"))));

    (base_url, api_key)
}

fn normalize_codex_tail(tail: &str) -> &str {
    let trimmed = tail.trim_matches('/');
    let parts: Vec<&str> = trimmed.split('/').collect();
    if parts.len() == 3
        && !parts[0].eq_ignore_ascii_case("v1")
        && parts[2].eq_ignore_ascii_case("responses")
    {
        "responses"
    } else {
        tail
    }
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

fn build_codex_upstream_url(
    base_url: &str,
    tail: &str,
    query: Option<&str>,
    is_chatgpt_backend: bool,
) -> String {
    let base = base_url.trim_end_matches('/');
    let mut tail_clean = tail.trim_start_matches('/');
    if is_chatgpt_backend && (tail_clean == "v1" || tail_clean.starts_with("v1/")) {
        tail_clean = tail_clean
            .strip_prefix("v1/")
            .or_else(|| tail_clean.strip_prefix("v1"))
            .unwrap_or(tail_clean);
    }
    if base.ends_with("/responses")
        && (tail_clean.eq_ignore_ascii_case("responses")
            || tail_clean.eq_ignore_ascii_case("v1/responses"))
    {
        tail_clean = "";
    }
    build_upstream_url(base, tail_clean, query)
}

fn is_loopback_target(raw: &str) -> bool {
    url::Url::parse(raw)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
        .is_some_and(|host| {
            host == "127.0.0.1" || host == "localhost" || host == "::1" || host == "[::1]"
        })
}

fn is_loopback_proxy_cycle(raw: &str) -> bool {
    let Ok(parsed) = url::Url::parse(raw) else {
        return false;
    };
    let loopback = parsed
        .host_str()
        .map(str::to_ascii_lowercase)
        .is_some_and(|host| {
            host == "127.0.0.1" || host == "localhost" || host == "::1" || host == "[::1]"
        });
    if !loopback {
        return false;
    }
    let lower_path = parsed.path().to_ascii_lowercase();
    lower_path == "/codex-proxy"
        || lower_path.starts_with("/codex-proxy/")
        || lower_path == "/claude-proxy"
        || lower_path.starts_with("/claude-proxy/")
}

fn is_anthropic_host(raw: &str) -> bool {
    url::Url::parse(raw)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
        .is_some_and(|host| host == "anthropic.com" || host.ends_with(".anthropic.com"))
}

fn merge_anthropic_beta(existing: Option<&str>, required: &str) -> String {
    let mut betas: Vec<&str> = existing
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if !betas.iter().any(|b| b.eq_ignore_ascii_case(required)) {
        betas.push(required);
    }
    betas.join(",")
}

fn official_account_id_from_provider(
    kind: &str,
    provider_id: &str,
    record: Option<&Value>,
) -> Option<String> {
    if let Some(rec) = record {
        let cfg = settings_config_object(rec);
        if let Some(id) = cfg["officialAccount"]["id"]
            .as_str()
            .filter(|id| multicc_core::official_accounts::valid_id(id))
        {
            return Some(id.to_owned());
        }
    }
    for prefix in [format!("{kind}-official-"), format!("{kind}-acct-")] {
        if let Some(rest) = provider_id.strip_prefix(&prefix) {
            if multicc_core::official_accounts::valid_id(rest) {
                return Some(rest.to_owned());
            }
        }
    }
    None
}

async fn read_claude_account_token(home: &std::path::Path, account_id: &str) -> Option<String> {
    let home = home.to_path_buf();
    let account_id = account_id.to_owned();
    let now_ms = super::now_ms();
    tokio::task::spawn_blocking(move || {
        let file = multicc_core::account_subscription::claude_account_file(&home, &account_id);
        let data =
            multicc_core::official_accounts::credential(&file, "readJson", None, false, None)
                .ok()?;
        let stored = multicc_core::provider_credentials::stored(&data);
        let usable = multicc_core::provider_credentials::run(&json!({
            "operation": "usable",
            "stored": stored,
            "now": now_ms as f64,
            "margin": 0,
        }))
        .ok()?;
        usable["token"].as_str().map(str::to_owned)
    })
    .await
    .ok()
    .flatten()
}

async fn resolve_claude_official_token(
    app: &std::sync::Arc<App>,
    provider_id: &str,
    record: Option<&Value>,
) -> Result<String, (u16, Value)> {
    use multicc_core::official_accounts::Vendor;

    if let Some(acct_id) = official_account_id_from_provider("claude", provider_id, record) {
        if let Some(token) = read_claude_account_token(&app.home_dir, &acct_id).await {
            return Ok(token);
        }
        let _ = super::account_routes::refresh_account(app, Vendor::Claude, &acct_id, true).await;
        if let Some(token) = read_claude_account_token(&app.home_dir, &acct_id).await {
            return Ok(token);
        }
        return Err((
            401,
            json!({
                "error": "Claude 官方账号凭证不可用或已过期，请重新登录",
                "code": "CLAUDE_OFFICIAL_AUTH_MISSING",
            }),
        ));
    }

    let data_root = app.data_root.clone();
    let selected = tokio::task::spawn_blocking(move || {
        multicc_core::official_accounts::selected(&data_root, Vendor::Claude).ok()
    })
    .await
    .ok()
    .flatten();
    if let Some(acct_id) = selected
        .as_deref()
        .filter(|id| *id != "global" && multicc_core::official_accounts::valid_id(id))
    {
        if let Some(token) = read_claude_account_token(&app.home_dir, acct_id).await {
            return Ok(token);
        }
        let _ = super::account_routes::refresh_account(app, Vendor::Claude, acct_id, true).await;
        if let Some(token) = read_claude_account_token(&app.home_dir, acct_id).await {
            return Ok(token);
        }
    }

    let cli = super::account_routes::read_global_claude(&app.home_dir).await;
    if let Some(token) =
        multicc_core::account_subscription::global_claude_token(&cli, super::now_ms())
    {
        return Ok(token);
    }
    let _ = super::account_routes::refresh_account(app, Vendor::Claude, "", true).await;
    let cli = super::account_routes::read_global_claude(&app.home_dir).await;
    if let Some(token) =
        multicc_core::account_subscription::global_claude_token(&cli, super::now_ms())
    {
        return Ok(token);
    }
    if let Ok(env_token) = std::env::var("CLAUDE_CODE_OAUTH_TOKEN") {
        let trimmed = env_token.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_owned());
        }
    }
    Err((
        401,
        json!({
            "error": "Claude 官方账号凭证不可用或已过期，请先完成登录",
            "code": "CLAUDE_OFFICIAL_AUTH_MISSING",
        }),
    ))
}

enum CodexOfficialAuth {
    ChatGpt {
        access_token: String,
        account_id: String,
    },
    ApiKey {
        api_key: String,
    },
}

fn parse_codex_auth_value(auth: &Value, now_ms: i64) -> Result<CodexOfficialAuth, &'static str> {
    let cred = multicc_core::provider_credentials::codex_credential(auth, now_ms as f64);
    if cred["ok"] == true {
        let access_token = cred["accessToken"].as_str().unwrap_or_default().to_owned();
        let account_id = cred["accountId"].as_str().unwrap_or_default().to_owned();
        if !access_token.is_empty() && !account_id.is_empty() {
            return Ok(CodexOfficialAuth::ChatGpt {
                access_token,
                account_id,
            });
        }
    }
    let reason = cred["reason"].as_str().unwrap_or("credential_unreadable");
    if reason == "access_token_expired" {
        return Err("access_token_expired");
    }
    if reason == "account_id_missing" {
        if let Some(access) = auth["tokens"]["access_token"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let claims = multicc_core::provider_credentials::jwt(access);
            if let Some(acct) = claims["https://api.openai.com/auth"]["chatgpt_account_id"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let expired = claims["exp"]
                    .as_f64()
                    .is_some_and(|exp| exp != 0.0 && exp * 1000.0 <= now_ms as f64);
                if expired {
                    return Err("access_token_expired");
                }
                return Ok(CodexOfficialAuth::ChatGpt {
                    access_token: access.to_owned(),
                    account_id: acct.to_owned(),
                });
            }
        }
    }
    if let Some(api_key) = auth["OPENAI_API_KEY"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Ok(CodexOfficialAuth::ApiKey {
            api_key: api_key.to_owned(),
        });
    }
    Err("credential_missing")
}

async fn read_codex_auth_json(home: &std::path::Path, account_id: &str) -> Value {
    let file = multicc_core::account_subscription::codex_auth_file(home, account_id);
    tokio::task::spawn_blocking(move || {
        multicc_core::official_accounts::credential(&file, "readJson", None, false, None)
            .unwrap_or(Value::Null)
    })
    .await
    .unwrap_or(Value::Null)
}

async fn resolve_codex_official_auth(
    app: &std::sync::Arc<App>,
    provider_id: &str,
    record: Option<&Value>,
) -> Result<(CodexOfficialAuth, String), (u16, Value)> {
    use multicc_core::official_accounts::Vendor;

    let acct_id =
        if let Some(explicit) = official_account_id_from_provider("codex", provider_id, record) {
            explicit
        } else {
            let data_root = app.data_root.clone();
            let selected = tokio::task::spawn_blocking(move || {
                multicc_core::official_accounts::selected(&data_root, Vendor::Codex).ok()
            })
            .await
            .ok()
            .flatten();
            selected
                .filter(|id| id != "global" && multicc_core::official_accounts::valid_id(id))
                .unwrap_or_default()
        };

    let auth = read_codex_auth_json(&app.home_dir, &acct_id).await;
    match parse_codex_auth_value(&auth, super::now_ms()) {
        Ok(resolved) => return Ok((resolved, acct_id)),
        Err("access_token_expired") => {
            let _ =
                super::account_routes::refresh_account(app, Vendor::Codex, &acct_id, true).await;
            let refreshed = read_codex_auth_json(&app.home_dir, &acct_id).await;
            if let Ok(resolved) = parse_codex_auth_value(&refreshed, super::now_ms()) {
                return Ok((resolved, acct_id));
            }
        }
        Err(_) => {}
    }

    if acct_id.is_empty() {
        if let Ok(env_key) = std::env::var("OPENAI_API_KEY") {
            let trimmed = env_key.trim();
            if !trimmed.is_empty() {
                return Ok((
                    CodexOfficialAuth::ApiKey {
                        api_key: trimmed.to_owned(),
                    },
                    acct_id,
                ));
            }
        }
    }

    Err((
        401,
        json!({
            "error": "Codex 官方账号凭证不可用或已过期，请先完成登录",
            "code": "CODEX_OFFICIAL_AUTH_MISSING",
        }),
    ))
}

async fn resolve_provider_egress_proxy(record: &Value) -> Result<Option<String>, String> {
    let binding = multicc_core::egress_plugin::parse_egress_binding(record.get("egressBinding"))?;
    match binding {
        Some(binding) => crate::egress_runtime::resolve_egress_proxy_url(&binding)
            .await
            .map(Some),
        None => Ok(None),
    }
}

async fn lookup_provider_or_alias(
    app: &std::sync::Arc<App>,
    kind: &'static str,
    provider_id: &str,
) -> Result<Option<Value>, String> {
    let lookup_app = app.clone();
    let pid = provider_id.to_owned();
    tokio::task::spawn_blocking(move || {
        if let Some(found) = super::providers::records::lookup(&lookup_app, kind, &pid)? {
            return Ok(Some(found));
        }
        let acct_prefix = format!("{kind}-acct-");
        if let Some(acct_id) = pid.strip_prefix(&acct_prefix) {
            let canonical = format!("{kind}-official-{acct_id}");
            if let Some(found) = super::providers::records::lookup(&lookup_app, kind, &canonical)? {
                return Ok(Some(found));
            }
            if multicc_core::official_accounts::valid_id(acct_id) {
                let root = multicc_core::account_subscription::official_root(&lookup_app.home_dir);
                let vendor = if kind == "codex" {
                    multicc_core::official_accounts::Vendor::Codex
                } else {
                    multicc_core::official_accounts::Vendor::Claude
                };
                if vendor.exists(&root, acct_id) {
                    return Ok(Some(json!({
                        "id": pid,
                        "appType": kind,
                        "builtinOfficial": true,
                        "settingsConfig": { "officialAccount": { "id": acct_id } }
                    })));
                }
            }
        }
        Ok(None)
    })
    .await
    .map_err(|error| error.to_string())?
}

const MAX_VOICE_RELAY_BODY_BYTES: usize = 32 * 1024 * 1024;

/// Raw `:providerId` of `POST /codex-proxy/<providerId>/voice/transcribe`.
fn codex_voice_provider_id(path: &str) -> Option<&str> {
    let trimmed = path.strip_suffix('/').unwrap_or(path);
    let parts: Vec<&str> = trimmed.split('/').collect();
    match parts.as_slice() {
        ["", prefix, id, voice, transcribe]
            if prefix.eq_ignore_ascii_case("codex-proxy")
                && !id.is_empty()
                && voice.eq_ignore_ascii_case("voice")
                && transcribe.eq_ignore_ascii_case("transcribe") =>
        {
            Some(id)
        }
        _ => None,
    }
}

pub fn claims_codex_voice_transcribe(method: &Method, path: &str) -> bool {
    *method == Method::POST && codex_voice_provider_id(path).is_some()
}

async fn resolve_voice_relay_provider(
    app: &std::sync::Arc<App>,
    provider_id: &str,
) -> Result<Option<(String, Value)>, String> {
    let (provider_id, record) = match lookup_provider_or_alias(app, "codex", provider_id).await {
        Ok(Some(row)) => (provider_id.to_owned(), row),
        Ok(None) => return Ok(None),
        Err(error) => return Err(error),
    };
    if !record.get("virtual").is_some_and(Value::is_object) {
        return Ok(Some((provider_id, record)));
    }
    let select_app = app.clone();
    let virtual_row = record.clone();
    let selected = tokio::task::spawn_blocking(move || {
        super::provider_balance::virtual_member(&select_app, &virtual_row, super::now_ms())
    })
    .await
    .ok()
    .and_then(Result::ok);
    let Some(member_id) = selected
        .as_ref()
        .and_then(|value| value["member"]["id"].as_str())
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
    else {
        return Err("虚拟组合暂无可用成员线路".to_string());
    };
    match lookup_provider_or_alias(app, "codex", &member_id).await {
        Ok(Some(row)) => Ok(Some((member_id, row))),
        Ok(None) => Err("虚拟组合成员线路不存在".to_string()),
        Err(error) => Err(error),
    }
}

/// `POST /codex-proxy/<providerId>/voice/transcribe`: borrowed/relayed Codex
/// lines call this host-side endpoint with their share credential and raw
/// audio bytes (`Content-Type: audio/...`). The host resolves its own provider
/// (official OAuth account, direct custom upstream, or another relay hop) and
/// returns `{ "text": "..." }`.
pub async fn handle_codex_voice_transcribe(
    app: std::sync::Arc<App>,
    request: axum::http::Request<Body>,
    peer: std::net::SocketAddr,
) -> Response<Body> {
    use http_body_util::BodyExt;

    let (parts, body) = request.into_parts();
    let ctx = RequestCtx::new(&parts);
    let Some(raw_id) = codex_voice_provider_id(&ctx.path) else {
        return express::error(&ctx, 404, "not found");
    };
    let extra_headers = match admission_for_app(&app, &ctx, &peer.ip().to_string()).await {
        Ok(admission) => admission.headers,
        Err(refusal) => return *refusal,
    };
    let Some(provider_id) = super::download::decode_uri_component(raw_id) else {
        return express::error(&ctx, 400, "Failed to decode param");
    };
    let (provider_id, record) = match resolve_voice_relay_provider(&app, &provider_id).await {
        Ok(Some(found)) => found,
        Ok(None) => {
            let mut resp = express::json(
                &ctx,
                404,
                &json!({"error": "Host 上对应的 Codex 线路已不存在", "code": "codex_transcribe_provider_not_found"}),
                NO_STORE,
            );
            append_headers(&mut resp, &extra_headers);
            return resp;
        }
        Err(error) => {
            let mut resp = express::json(
                &ctx,
                503,
                &json!({"error": error, "code": "codex_transcribe_provider_unsupported"}),
                NO_STORE,
            );
            append_headers(&mut resp, &extra_headers);
            return resp;
        }
    };
    let collected = match http_body_util::Limited::new(body, MAX_VOICE_RELAY_BODY_BYTES)
        .collect()
        .await
    {
        Ok(bytes) => bytes.to_bytes(),
        Err(_) => {
            let mut resp = express::json(
                &ctx,
                413,
                &json!({"error": "音频请求体超过借道转写上限", "code": "codex_transcribe_payload_too_large"}),
                NO_STORE,
            );
            append_headers(&mut resp, &extra_headers);
            return resp;
        }
    };
    if collected.is_empty() {
        let mut resp = express::json(
            &ctx,
            400,
            &json!({"error": "缺少音频数据", "code": "codex_transcribe_unsupported_audio"}),
            NO_STORE,
        );
        append_headers(&mut resp, &extra_headers);
        return resp;
    }
    let content_type = parts
        .headers
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .trim()
        .to_owned();
    let mime =
        if super::voice_native::codex_transcribe::canonical_audio_mime(&content_type).is_some() {
            content_type
        } else {
            super::voice_native::codex_transcribe::detect_audio_mime(&collected)
                .map(str::to_owned)
                .unwrap_or(content_type)
        };
    match super::voice_native::codex_transcribe::transcribe_provider_record(
        &app,
        &record,
        &provider_id,
        &mime,
        &collected,
    )
    .await
    {
        Ok(text) => {
            let mut resp = express::json(&ctx, 200, &json!({"text": text}), NO_STORE);
            append_headers(&mut resp, &extra_headers);
            resp
        }
        Err(error) => {
            let mut resp = express::json(
                &ctx,
                error.status,
                &json!({"error": error.message, "code": error.code}),
                NO_STORE,
            );
            append_headers(&mut resp, &extra_headers);
            resp
        }
    }
}

/// 无 Node 模式下的协议推理代理转发：
/// - `/claude-proxy/<providerId>/(aux|remote|cli-relay)/*`（含 Claude 官方 OAuth 账号中转）
/// - `/codex-proxy/<providerId>/*`（含自定义供应商与 Codex 官方 ChatGPT OAuth 账号中转）
/// - 流式回传上游 SSE 响应，不截断长流；同步提取 Claude `anthropic-ratelimit-*` 响应头
pub async fn handle_inference(
    app: std::sync::Arc<App>,
    request: axum::http::Request<Body>,
    peer: std::net::SocketAddr,
) -> Response<Body> {
    use http_body_util::BodyExt;

    let (parts, body) = request.into_parts();
    let ctx = RequestCtx::new(&parts);
    let Some(route) = parse_inference_path(&ctx.path) else {
        return express::error(&ctx, 404, "not found");
    };
    let lane = route.lane;
    let tail_owned = route.tail.to_owned();
    let query_owned = parts.uri.query().map(str::to_owned);
    let Some(provider_id) = super::download::decode_uri_component(route.raw_id) else {
        return express::error(&ctx, 400, "Failed to decode param");
    };

    let peer_str = peer.ip().to_string();
    let uses_relay_admission = matches!(lane, InferenceLane::ClaudeRemote | InferenceLane::Codex);
    let (extra_headers, relay_share) = if uses_relay_admission {
        match admission_for_app(&app, &ctx, &peer_str).await {
            Ok(admission) => (admission.headers, admission.share),
            Err(refusal) => return *refusal,
        }
    } else {
        if !app.auth.has_local() {
            return super::auth_runtime_unavailable();
        }
        let snapshot = match app.auth.snapshot().await {
            Ok(s) => s,
            Err(_) => return super::auth_runtime_unavailable(),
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
        (Vec::new(), None)
    };

    let kind = if lane == InferenceLane::Codex {
        "codex"
    } else {
        "claude"
    };
    let (provider_id, record) = match lookup_provider_or_alias(&app, kind, &provider_id).await {
        Ok(Some(row)) => {
            if row.get("virtual").is_some_and(Value::is_object) {
                let select_app = app.clone();
                let virtual_row = row.clone();
                let selected = tokio::task::spawn_blocking(move || {
                    super::provider_balance::virtual_member(
                        &select_app,
                        &virtual_row,
                        super::now_ms(),
                    )
                })
                .await
                .ok()
                .and_then(Result::ok);
                let Some(member_id) = selected
                    .as_ref()
                    .and_then(|v| v["member"]["id"].as_str())
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                else {
                    return express::json(
                        &ctx,
                        503,
                        &json!({"error": "虚拟组合暂无可用成员线路", "code": "VIRTUAL_NO_AVAILABLE_MEMBER"}),
                        NO_STORE,
                    );
                };
                match lookup_provider_or_alias(&app, kind, &member_id).await {
                    Ok(Some(member_row)) => (member_id, member_row),
                    _ => {
                        return express::json(
                            &ctx,
                            503,
                            &json!({"error": "虚拟组合成员线路不存在", "code": "VIRTUAL_MEMBER_MISSING"}),
                            NO_STORE,
                        );
                    }
                }
            } else {
                (provider_id, row)
            }
        }
        Ok(None) => {
            return express::json(
                &ctx,
                404,
                &json!({"error": "provider not found", "code": "PROVIDER_NOT_FOUND"}),
                NO_STORE,
            );
        }
        Err(_) => {
            return express::json(
                &ctx,
                500,
                &json!({"error": "provider lookup failed", "code": "PROVIDER_LOOKUP_FAILED"}),
                NO_STORE,
            );
        }
    };

    let collected = match http_body_util::Limited::new(body, MAX_INFERENCE_BODY_BYTES)
        .collect()
        .await
    {
        Ok(bytes) => bytes.to_bytes(),
        Err(_) => {
            let err_body = multicc_cpr::payload_prune::payload_too_large_body(
                format!(
                    "请求体超过中继最大读取上限（{}），无法安全转发；请压缩上下文后重试。",
                    multicc_cpr::payload_prune::format_mib(MAX_INFERENCE_BODY_BYTES)
                ),
                None,
                None,
                MAX_INFERENCE_BODY_BYTES,
            );
            return express::json(&ctx, 413, &err_body, NO_STORE);
        }
    };

    let mut forward_headers: std::collections::BTreeMap<String, String> =
        std::collections::BTreeMap::new();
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
                | "accept-encoding"
        ) {
            continue;
        }
        if let Ok(val) = value.to_str() {
            forward_headers.insert(lower, val.to_owned());
        }
    }

    let mut outgoing_body = collected.to_vec();
    let fallback_model = if relay_share.is_some() && parts.method == Method::POST {
        serde_json::from_slice::<Value>(&outgoing_body)
            .ok()
            .and_then(|v| {
                v.get("model")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            })
    } else {
        None
    };
    let prune_protocol = if parts.method == Method::POST {
        match lane {
            InferenceLane::Codex => {
                let api_tail = normalize_codex_tail(&tail_owned);
                (api_tail.eq_ignore_ascii_case("responses")
                    || api_tail.eq_ignore_ascii_case("v1/responses"))
                .then_some(multicc_cpr::payload_prune::Protocol::CodexResponses)
            }
            InferenceLane::ClaudeAux
            | InferenceLane::ClaudeRemote
            | InferenceLane::ClaudeCliRelay => {
                let tail_lower = tail_owned.to_ascii_lowercase();
                (tail_lower.ends_with("messages") || tail_lower.ends_with("messages/count_tokens"))
                    .then_some(multicc_cpr::payload_prune::Protocol::ClaudeMessages)
            }
        }
    } else {
        None
    };
    let relay_prune_policy = multicc_cpr::payload_prune::PrunePolicy::provider_relay();
    let incoming_body_len = outgoing_body.len();
    if let Some(proto) = prune_protocol {
        if let Some(report) = multicc_cpr::payload_prune::prune_bytes_if_needed(
            proto,
            &mut outgoing_body,
            relay_prune_policy,
        ) {
            eprintln!(
                "[multicc-relay] pruned {} old tool image(s) ({} entry/entries, {} kept) for provider {}: {} -> {}",
                report.pruned_images,
                report.pruned_entries,
                report.kept_images,
                provider_id,
                multicc_cpr::payload_prune::format_mib(report.before_bytes),
                multicc_cpr::payload_prune::format_mib(report.after_bytes),
            );
        }
        if outgoing_body.len() > relay_prune_policy.max_forward_bytes {
            let err_body = multicc_cpr::payload_prune::payload_too_large_body(
                format!(
                    "请求体过大（原始 {}，裁剪旧工具图片后仍为 {}，超过中继上限 {}）。请压缩上下文后重试。",
                    multicc_cpr::payload_prune::format_mib(incoming_body_len),
                    multicc_cpr::payload_prune::format_mib(outgoing_body.len()),
                    multicc_cpr::payload_prune::format_mib(relay_prune_policy.max_forward_bytes),
                ),
                Some(incoming_body_len),
                Some(outgoing_body.len()),
                relay_prune_policy.max_forward_bytes,
            );
            return express::json(&ctx, 413, &err_body, NO_STORE);
        }
    }
    let target_url = if lane == InferenceLane::Codex {
        let cfg = settings_config_object(&record);
        let is_official_id = provider_id == "codex-official"
            || provider_id.starts_with("codex-official-")
            || provider_id.starts_with("codex-acct-");
        let is_official = is_official_id
            || record["builtinOfficial"] == true
            || multicc_cpr::codex_official::is_official(&record, &cfg);
        let api_tail = normalize_codex_tail(&tail_owned);

        if is_official {
            let (auth, _acct_id) =
                match resolve_codex_official_auth(&app, &provider_id, Some(&record)).await {
                    Ok(pair) => pair,
                    Err((status, body)) => return express::json(&ctx, status, &body, NO_STORE),
                };
            match auth {
                CodexOfficialAuth::ChatGpt {
                    access_token,
                    account_id,
                } => {
                    let base = std::env::var("CODEX_OFFICIAL_BASE_URL")
                        .ok()
                        .map(|s| s.trim().to_owned())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "https://chatgpt.com/backend-api/codex".to_owned());
                    multicc_cpr::codex_official::headers(
                        &mut forward_headers,
                        &access_token,
                        &account_id,
                    );
                    if !outgoing_body.is_empty() {
                        if let Ok(mut parsed_body) = serde_json::from_slice::<Value>(&outgoing_body)
                        {
                            if parsed_body.is_object() {
                                multicc_cpr::codex_official::body(&mut parsed_body);
                                if let Ok(encoded) = serde_json::to_vec(&parsed_body) {
                                    outgoing_body = encoded;
                                }
                            }
                        }
                    }
                    build_codex_upstream_url(&base, api_tail, query_owned.as_deref(), true)
                }
                CodexOfficialAuth::ApiKey { api_key } => {
                    let base = std::env::var("OPENAI_BASE_URL")
                        .ok()
                        .map(|s| s.trim().to_owned())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "https://api.openai.com/v1".to_owned());
                    forward_headers.insert("authorization".into(), format!("Bearer {api_key}"));
                    build_codex_upstream_url(&base, api_tail, query_owned.as_deref(), false)
                }
            }
        } else {
            let (base_url, api_key) = codex_custom_upstream_config(&record);
            let Some(base_url) = base_url else {
                return express::json(
                    &ctx,
                    502,
                    &json!({
                        "error": "codex provider baseUrl not configured",
                        "code": "PROVIDER_BASE_URL_MISSING",
                    }),
                    NO_STORE,
                );
            };
            if let Some(key) = api_key {
                forward_headers.insert("authorization".into(), format!("Bearer {key}"));
            }
            build_codex_upstream_url(&base_url, api_tail, query_owned.as_deref(), false)
        }
    } else {
        let (base_url, auth_token, api_key) = claude_custom_upstream_config(&record);
        let is_official_id = provider_id == "claude-official"
            || provider_id.starts_with("claude-official-")
            || provider_id.starts_with("claude-acct-");
        let use_official_oauth =
            base_url.is_none() || (is_official_id && auth_token.is_none() && api_key.is_none());

        if use_official_oauth {
            let oauth_token =
                match resolve_claude_official_token(&app, &provider_id, Some(&record)).await {
                    Ok(token) => token,
                    Err((status, body)) => return express::json(&ctx, status, &body, NO_STORE),
                };
            let official_base = std::env::var("CLAUDE_OFFICIAL_BASE_URL")
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "https://api.anthropic.com".to_owned());
            forward_headers.remove("x-api-key");
            forward_headers.insert("authorization".into(), format!("Bearer {oauth_token}"));
            let merged_beta = merge_anthropic_beta(
                forward_headers.get("anthropic-beta").map(String::as_str),
                "oauth-2025-04-20",
            );
            forward_headers.insert("anthropic-beta".into(), merged_beta);
            build_upstream_url(&official_base, &tail_owned, query_owned.as_deref())
        } else {
            let base_url = base_url.expect("checked Some above");
            let url = build_upstream_url(&base_url, &tail_owned, query_owned.as_deref());
            if let Some(token) = auth_token.as_deref() {
                forward_headers.insert("authorization".into(), format!("Bearer {token}"));
            }
            if let Some(key) = api_key.as_deref() {
                forward_headers.insert("x-api-key".into(), key.to_owned());
                if auth_token.is_none() && !is_anthropic_host(&url) {
                    forward_headers.insert("authorization".into(), format!("Bearer {key}"));
                }
            }
            url
        }
    };

    if is_loopback_proxy_cycle(&target_url) {
        return express::json(
            &ctx,
            502,
            &json!({
                "error": "provider upstream points back to local proxy",
                "code": "PROXY_LOOP_DETECTED",
            }),
            NO_STORE,
        );
    }

    let egress_proxy = match resolve_provider_egress_proxy(&record).await {
        Ok(proxy) => proxy,
        Err(error) => {
            return express::json(
                &ctx,
                502,
                &json!({
                    "error": format!("provider egress proxy unavailable: {error}"),
                    "code": "EGRESS_PROXY_UNAVAILABLE",
                }),
                NO_STORE,
            );
        }
    };

    type RelayClientKey = (
        String,
        Option<std::ffi::OsString>,
        Option<multicc_core::chat_history_cache::FileStamp>,
    );
    static RELAY_CLIENTS: std::sync::LazyLock<
        std::sync::Mutex<std::collections::HashMap<RelayClientKey, reqwest::Client>>,
    > = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

    let loopback = is_loopback_target(&target_url);
    let extra_ca = std::env::var_os("NODE_EXTRA_CA_CERTS").filter(|p| !p.is_empty());
    let extra_ca_stamp = extra_ca
        .as_ref()
        .and_then(|p| multicc_core::chat_history_cache::file_stamp(std::path::Path::new(p)).ok());
    let pool_key = (
        if loopback {
            "loopback".to_string()
        } else if let Some(proxy_url) = egress_proxy.as_deref() {
            format!("proxy:{proxy_url}")
        } else {
            "system".to_string()
        },
        extra_ca,
        extra_ca_stamp,
    );
    let cached_client = RELAY_CLIENTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&pool_key)
        .cloned();
    let client = match cached_client {
        Some(c) => c,
        None => {
            let mut client_builder = multicc_core::tls::apply_extra_ca_certs(
                reqwest::Client::builder().connect_timeout(INFERENCE_CONNECT_TIMEOUT),
            );
            if loopback {
                client_builder = client_builder.no_proxy();
            } else if let Some(proxy_url) = egress_proxy.as_deref() {
                match reqwest::Proxy::all(proxy_url) {
                    Ok(proxy) => {
                        client_builder = client_builder.proxy(proxy);
                    }
                    Err(error) => {
                        return express::json(
                            &ctx,
                            502,
                            &json!({
                                "error": format!("invalid egress proxy url: {error}"),
                                "code": "EGRESS_PROXY_INVALID",
                            }),
                            NO_STORE,
                        );
                    }
                }
            }
            match client_builder.build() {
                Ok(c) => {
                    let mut map = RELAY_CLIENTS.lock().unwrap_or_else(|e| e.into_inner());
                    if map.len() >= 32 {
                        map.clear();
                    }
                    map.entry(pool_key).or_insert(c).clone()
                }
                Err(error) => {
                    return express::json(
                        &ctx,
                        502,
                        &json!({"error": format!("proxy client error: {error}"), "code": "PROXY_CLIENT_ERROR"}),
                        NO_STORE,
                    );
                }
            }
        }
    };

    let method = reqwest::Method::from_bytes(parts.method.as_str().as_bytes())
        .unwrap_or(reqwest::Method::POST);
    let mut outgoing_bytes = axum::body::Bytes::from(outgoing_body);
    let mut pruned_on_upstream_413 = false;
    let upstream = loop {
        let mut req_builder = client.request(method.clone(), &target_url);
        for (name, val) in &forward_headers {
            req_builder = req_builder.header(name.as_str(), val.as_str());
        }
        if !outgoing_bytes.is_empty() {
            req_builder = req_builder.body(outgoing_bytes.clone());
        }

        let resp = match tokio::time::timeout(INFERENCE_HEADERS_TIMEOUT, req_builder.send()).await {
            Ok(Ok(resp)) => resp,
            Ok(Err(error)) => {
                return express::json(
                    &ctx,
                    502,
                    &json!({"error": format!("upstream request failed: {error}"), "code": "UPSTREAM_UNREACHABLE"}),
                    NO_STORE,
                );
            }
            Err(_) => {
                return express::json(
                    &ctx,
                    504,
                    &json!({"error": "upstream response headers timed out", "code": "UPSTREAM_TIMEOUT"}),
                    NO_STORE,
                );
            }
        };
        if resp.status() == reqwest::StatusCode::PAYLOAD_TOO_LARGE && !pruned_on_upstream_413 {
            if let Some(proto) = prune_protocol {
                let mut candidate = outgoing_bytes.to_vec();
                if let Some(report) =
                    multicc_cpr::payload_prune::prune_bytes_for_upstream_413(proto, &mut candidate)
                {
                    eprintln!(
                        "[multicc-relay] upstream returned 413 for provider {}; pruned {} tool image(s) ({} -> {}) and retrying once",
                        provider_id,
                        report.pruned_images,
                        multicc_cpr::payload_prune::format_mib(report.before_bytes),
                        multicc_cpr::payload_prune::format_mib(report.after_bytes),
                    );
                    outgoing_bytes = axum::body::Bytes::from(candidate);
                    pruned_on_upstream_413 = true;
                    continue;
                }
            }
        }
        break resp;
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

    if lane != InferenceLane::Codex {
        if let Some(summary) = multicc_core::claude_quota::extract(&header_map) {
            let now = super::now_ms();
            let data_root = app.data_root.clone();
            let history_app = app.clone();
            let pid = provider_id.clone();
            tokio::task::spawn_blocking(move || {
                if let Ok(mut guard) = history_app.provider_limit_history.lock() {
                    super::provider_limit_history::record(
                        &data_root, "claude", &pid, &summary, now, &mut guard,
                    );
                }
            });
        }
    }

    let mut builder = Response::builder().status(status);
    for (name, val) in response_headers {
        if let (Ok(hn), Ok(hv)) = (
            axum::http::HeaderName::try_from(name.as_str()),
            axum::http::HeaderValue::try_from(val.as_str()),
        ) {
            builder = builder.header(hn, hv);
        }
    }
    let track_relay_usage = relay_share.is_some()
        && parts.method == Method::POST
        && (200..300).contains(&status)
        && !tail_owned.to_ascii_lowercase().ends_with("count_tokens");
    let body = if track_relay_usage {
        let share = relay_share.expect("checked is_some");
        let is_sse = header_map
            .get("content-type")
            .and_then(Value::as_str)
            .is_some_and(|ct| ct.to_ascii_lowercase().contains("text/event-stream"));
        let usage_ctx = RelayUsageContext {
            data_root: app.data_root.clone(),
            share,
        };
        Body::from_stream(RelayUsageTeeStream::new(
            upstream.bytes_stream(),
            lane != InferenceLane::Codex,
            is_sse,
            usage_ctx,
            fallback_model,
        ))
    } else {
        Body::from_stream(upstream.bytes_stream())
    };
    let mut response = builder
        .body(body)
        .unwrap_or_else(|_| express::error(&ctx, 502, "failed to build proxy response"));
    append_headers(&mut response, &extra_headers);
    response
}

struct RelayUsageTeeStream<S> {
    inner: std::pin::Pin<Box<S>>,
    observer: multicc_cpr::observer::Observer,
    recorded: bool,
    ctx: RelayUsageContext,
    fallback_model: Option<String>,
}

impl<S> RelayUsageTeeStream<S> {
    fn new(
        inner: S,
        claude: bool,
        sse: bool,
        ctx: RelayUsageContext,
        fallback_model: Option<String>,
    ) -> Self {
        Self {
            inner: Box::pin(inner),
            observer: multicc_cpr::observer::Observer::new(claude, sse),
            recorded: false,
            ctx,
            fallback_model,
        }
    }

    fn flush_once(&mut self) {
        if self.recorded {
            return;
        }
        self.recorded = true;
        self.observer.finish();
        let model = self
            .observer
            .model
            .clone()
            .or_else(|| self.fallback_model.clone())
            .unwrap_or_else(|| "unknown".to_owned());
        let delta = match self.observer.usage.as_ref() {
            Some(u) => RelayUsageDelta {
                input_tokens: u["inputTokens"].as_u64().unwrap_or(0),
                output_tokens: u["outputTokens"].as_u64().unwrap_or(0),
                cache_write: u["cacheWrite"].as_u64().unwrap_or(0),
                cache_read: u["cacheRead"].as_u64().unwrap_or(0),
                requests: 1,
                turns: 0,
                requests_without_usage: 0,
            },
            None => RelayUsageDelta {
                requests: 1,
                requests_without_usage: 1,
                ..Default::default()
            },
        };
        let ctx = self.ctx.clone();
        let day = relay_usage::local_day_today();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn_blocking(move || {
                if let Err(err) =
                    relay_usage::record(&ctx.data_root, &day, &ctx.share, &model, delta)
                {
                    eprintln!("[multicc-relay] relay usage write failed: {err}");
                }
            });
        } else if let Err(err) =
            relay_usage::record(&ctx.data_root, &day, &ctx.share, &model, delta)
        {
            eprintln!("[multicc-relay] relay usage write failed: {err}");
        }
    }
}

impl<S, E> futures_util::Stream for RelayUsageTeeStream<S>
where
    S: futures_util::Stream<Item = Result<axum::body::Bytes, E>> + Unpin,
{
    type Item = Result<axum::body::Bytes, E>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        match self.inner.as_mut().poll_next(cx) {
            std::task::Poll::Ready(Some(Ok(chunk))) => {
                self.observer.feed(&chunk);
                std::task::Poll::Ready(Some(Ok(chunk)))
            }
            std::task::Poll::Ready(Some(Err(err))) => {
                self.flush_once();
                std::task::Poll::Ready(Some(Err(err)))
            }
            std::task::Poll::Ready(None) => {
                self.flush_once();
                std::task::Poll::Ready(None)
            }
            std::task::Poll::Pending => std::task::Poll::Pending,
        }
    }
}

impl<S> Drop for RelayUsageTeeStream<S> {
    fn drop(&mut self) {
        self.flush_once();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_usage_ctx(label: &str) -> (std::path::PathBuf, RelayUsageContext) {
        let dir = std::env::temp_dir().join(format!(
            "multicc-relay-tee-test-{}-{}",
            label,
            multicc_core::random_id::random_uuid_v4().unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let ctx = RelayUsageContext {
            data_root: dir.clone(),
            share: RelayShareMeta {
                share_id: "share_tee".into(),
                app_type: "claude".into(),
                provider_id: "p1".into(),
                provider_name: "Claude Main".into(),
                label: "Tee Test".into(),
                mode: "proxy".into(),
                token_fingerprint: "0123456789ab".into(),
            },
        };
        (dir, ctx)
    }

    #[tokio::test]
    async fn tee_stream_records_once_on_completion() {
        use futures_util::StreamExt;
        let (dir, ctx) = test_usage_ctx("complete");
        let chunks: Vec<Result<axum::body::Bytes, std::io::Error>> = vec![
            Ok(axum::body::Bytes::from_static(
                b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"model\":\"claude-sonnet-4\",\"usage\":{\"input_tokens\":50,\"cache_read_input_tokens\":200,\"output_tokens\":1}}}\n\n",
            )),
            Ok(axum::body::Bytes::from_static(
                b"event: message_delta\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":19}}\n\n",
            )),
        ];
        let mut tee = RelayUsageTeeStream::new(
            futures_util::stream::iter(chunks),
            true,
            true,
            ctx,
            Some("fallback-model".into()),
        );
        while let Some(item) = tee.next().await {
            assert!(item.is_ok());
        }
        drop(tee);
        let day = relay_usage::local_day_today();
        let mut ledger = Value::Null;
        for _ in 0..40 {
            ledger = relay_usage::read_ledger(&dir).unwrap();
            if ledger[&day]["share_tee"]["byModel"]["claude-sonnet-4"]["requests"].as_u64()
                == Some(1)
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        let bucket = &ledger[&day]["share_tee"]["byModel"]["claude-sonnet-4"];
        assert_eq!(bucket["inputTokens"], 50);
        assert_eq!(bucket["cacheRead"], 200);
        assert_eq!(bucket["outputTokens"], 19);
        assert_eq!(bucket["requests"], 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn tee_stream_records_on_early_drop() {
        use futures_util::StreamExt;
        let (dir, ctx) = test_usage_ctx("drop");
        let chunks: Vec<Result<axum::body::Bytes, std::io::Error>> = vec![
            Ok(axum::body::Bytes::from_static(
                b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":33,\"output_tokens\":4}}}\n\n",
            )),
            Ok(axum::body::Bytes::from_static(b"event: ping\ndata: {}\n\n")),
        ];
        let mut tee = RelayUsageTeeStream::new(
            futures_util::stream::iter(chunks),
            true,
            true,
            ctx,
            Some("claude-haiku".into()),
        );
        assert!(tee.next().await.is_some());
        drop(tee);
        let day = relay_usage::local_day_today();
        let mut ledger = Value::Null;
        for _ in 0..40 {
            ledger = relay_usage::read_ledger(&dir).unwrap();
            if ledger[&day]["share_tee"]["byModel"]["claude-haiku"]["requests"].as_u64() == Some(1)
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        let bucket = &ledger[&day]["share_tee"]["byModel"]["claude-haiku"];
        assert_eq!(bucket["inputTokens"], 33);
        assert_eq!(bucket["outputTokens"], 4);
        assert_eq!(bucket["requests"], 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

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

    #[test]
    fn inference_path_claims_cli_relay_and_codex_without_stealing_control_routes() {
        assert_eq!(
            parse_inference_path("/claude-proxy/claude-official/cli-relay/v1/messages"),
            Some(InferenceRoute {
                lane: InferenceLane::ClaudeCliRelay,
                raw_id: "claude-official",
                tail: "v1/messages",
            })
        );
        assert_eq!(
            parse_inference_path("/claude-proxy/p1/aux/v1/messages"),
            Some(InferenceRoute {
                lane: InferenceLane::ClaudeAux,
                raw_id: "p1",
                tail: "v1/messages",
            })
        );
        assert_eq!(
            parse_inference_path("/claude-proxy/p1/remote/v1/messages"),
            Some(InferenceRoute {
                lane: InferenceLane::ClaudeRemote,
                raw_id: "p1",
                tail: "v1/messages",
            })
        );
        assert_eq!(
            parse_inference_path("/codex-proxy/codex-official/responses"),
            Some(InferenceRoute {
                lane: InferenceLane::Codex,
                raw_id: "codex-official",
                tail: "responses",
            })
        );
        assert_eq!(
            parse_inference_path("/codex-proxy/codex-acct-0123456789abcdef/v1/responses"),
            Some(InferenceRoute {
                lane: InferenceLane::Codex,
                raw_id: "codex-acct-0123456789abcdef",
                tail: "v1/responses",
            })
        );
        assert_eq!(
            parse_inference_path("/codex-proxy/custom/chat/completions"),
            Some(InferenceRoute {
                lane: InferenceLane::Codex,
                raw_id: "custom",
                tail: "chat/completions",
            })
        );

        for excluded in [
            "/claude-proxy/p1/remote/models",
            "/claude-proxy/p1/remote/quota",
            "/claude-proxy/p1/remote/cli-turn",
            "/claude-proxy/p1/remote/cli-ping",
            "/codex-proxy/p1/models",
            "/codex-proxy/p1/models/",
            "/codex-proxy/p1/quota",
            "/codex-proxy/p1/cli-ping",
            "/codex-proxy/p1/cli-turn",
            "/codex-proxy/p1/voice/transcribe",
            "/codex-proxy/p1/",
            "/codex-proxy//responses",
        ] {
            assert!(
                !claims_inference(excluded),
                "path must not be claimed as inference: {excluded}"
            );
        }

        assert!(claims_codex_voice_transcribe(
            &Method::POST,
            "/codex-proxy/p1/voice/transcribe"
        ));
        assert!(claims_codex_voice_transcribe(
            &Method::POST,
            "/codex-proxy/p1/voice/transcribe/"
        ));
        assert!(!claims_codex_voice_transcribe(
            &Method::GET,
            "/codex-proxy/p1/voice/transcribe"
        ));
        assert!(!claims_codex_voice_transcribe(
            &Method::POST,
            "/codex-proxy/p1/transcribe"
        ));
        assert!(!claims_codex_voice_transcribe(
            &Method::POST,
            "/codex-proxy//voice/transcribe"
        ));
    }

    #[test]
    fn codex_toml_and_url_helpers_resolve_cleanly() {
        let toml = r#"
model_provider = "custom"

[model_providers.other]
base_url = "https://other.example/v1"

[model_providers.custom]
name = "Custom"
base_url = "https://api.example.com/v1" # trailing comment
"#;
        assert_eq!(
            extract_toml_codex_base_url(toml).as_deref(),
            Some("https://api.example.com/v1")
        );
        assert_eq!(
            build_codex_upstream_url(
                "https://chatgpt.com/backend-api/codex",
                "v1/responses",
                None,
                true
            ),
            "https://chatgpt.com/backend-api/codex/responses"
        );
        assert_eq!(
            build_codex_upstream_url(
                "https://relay.example/v1/responses",
                "responses",
                Some("x=1"),
                false
            ),
            "https://relay.example/v1/responses?x=1"
        );
        assert_eq!(
            merge_anthropic_beta(Some("interleaved-thinking-2025-05-14"), "oauth-2025-04-20"),
            "interleaved-thinking-2025-05-14,oauth-2025-04-20"
        );
        assert_eq!(
            merge_anthropic_beta(Some("oauth-2025-04-20"), "oauth-2025-04-20"),
            "oauth-2025-04-20"
        );
        assert_eq!(
            official_account_id_from_provider("codex", "codex-acct-0123456789abcdef", None)
                .as_deref(),
            Some("0123456789abcdef")
        );
    }
}

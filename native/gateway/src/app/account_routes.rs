//! The account / credential route cluster retired from `src/routes/claude-accounts.js`,
//! `codex-accounts.js`, `zcode-auth.js`, `cli-key-accounts.js`, `kimi-auth.js`,
//! `claude-oauth.js`, `codex-oauth.js` and `commandcode-auth.js`:
//!
//! * `GET|HEAD|POST /api/claude/accounts`
//! * `POST          /api/claude/accounts/:id/activate`
//! * `GET|HEAD      /api/claude/accounts/:id/login-status`
//! * `POST          /api/claude/accounts/:id/login-callback`
//! * `POST          /api/claude/accounts/:id/relogin`
//! * `DELETE        /api/claude/accounts/:id`
//! * `GET|HEAD      /api/claude/accounts/:id/quota`
//! * the same seven shapes under `/api/codex/accounts` minus the quota read
//! * `GET|HEAD|PUT  /api/zcode/auth`, `POST /api/zcode/auth/sync`,
//!   `GET|HEAD      /api/zcode/auth/check`
//! * `GET|HEAD|PUT  /api/kimi/auth`, `GET|HEAD /api/kimi/auth/check`
//! * `GET|HEAD|POST /api/cli-accounts/:cli`, `PATCH|DELETE /api/cli-accounts/:cli/:id`
//! * `GET|HEAD      /api/{claude,codex}/oauth/status`, `POST /api/{claude,codex}/oauth/login`
//! * `GET|HEAD      /api/commandcode/auth/status`, `POST /api/commandcode/auth/login`
//!
//! The standalone front door owns credential storage, PKCE and vendor CLI auth.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Method, Response};
pub use multicc_core::account_routes::Route;
use multicc_core::account_routes::{self, segments};
use multicc_core::http_gate::error_dto;
use serde_json::{json, Map, Value};

use crate::app::express::{self, RequestCtx};
use crate::app::App;
use crate::host_port;
use multicc_core::official_accounts::Vendor;

mod cli_auth;
pub(crate) mod key_accounts;
mod oauth;
mod official;
mod refresh;

pub use key_accounts::read_cli_key;
pub(super) use oauth::LoginFlows;
pub(crate) use official::record_windows;
pub(crate) use refresh::claude_get;
pub(super) use refresh::{read_global_claude, RefreshState};

type Reply = (u16, Value);

async fn blocking<T: Send + 'static>(
    operation: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(operation)
        .await
        .map_err(|_| "account operation interrupted")?
}

fn error(status: u16, message: &str) -> Reply {
    (status, json!({"ok":false,"error":message}))
}

/// Owns the periodic credential refresh and usage polling loops.
pub fn start_refresh(app: &Arc<App>) -> tokio::task::JoinHandle<()> {
    refresh::start(app)
}

pub async fn refresh_account(app: &Arc<App>, vendor: Vendor, id: &str, force: bool) -> Value {
    refresh::check(app, vendor, id, force).await
}

/// The host port the Node child serves (`src/routes/account-routes-host.js`).
const HOST_PATH: &str = "/api/__host/account-routes";

pub fn claim(method: &Method, path: &str) -> Option<Route> {
    account_routes::claim(method.as_str(), path)
}

/// This cluster's own share of Express's automatic `OPTIONS` `Allow` for the
/// front-door union (`super::OPTIONS_SOURCES`).
pub fn options_share(path: &str) -> Option<String> {
    account_routes::options_share(path)
}

/// `decodeURIComponent` for one parameter; `None` is Express's 400.
#[allow(clippy::result_large_err)]
// the Err is the Express-style 400 response value; axum Response is wide but owned
fn decoded(ctx: &RequestCtx, raw: &str) -> Result<String, Response<Body>> {
    super::download::decode_uri_component(raw)
        .ok_or_else(|| express::error(ctx, 400, "Failed to decode param"))
}

fn unavailable(ctx: &RequestCtx) -> Response<Body> {
    express::json(
        ctx,
        503,
        &json!({
            "error": "账号管理接口尚未就绪，请更新原生模块",
            "code": "rust_backend_unavailable",
        }),
        &[],
    )
}

/// The host answered a non-200: the operation ran and threw, which the retired
/// `safeErrorHandler` rendered as a 500. Anything else (connect refusal, reset,
/// timeout, truncated reply) means we never got a complete answer: the 503.
fn answered_but_failed(error: &std::io::Error) -> bool {
    if error.kind() != std::io::ErrorKind::InvalidData {
        return false;
    }
    let text = error.to_string();
    text.starts_with("host port: status ") || text == "host port: chunked reply"
}

fn host_failed(ctx: &RequestCtx) -> Response<Body> {
    express::error(ctx, 500, "account route failed")
}

/// One host round trip carrying the op, the decoded parameters and the body the
/// retired handler read (`{}` when body-parser produced no body, `null` for a
/// JSON `null`, exactly as Express left `req.body`). The host answers
/// `{ ok: true, value }`; `value` is the `{ status, body }` (or `{ threw, … }`)
/// the retired handler produced.
#[allow(clippy::result_large_err)]
// the Err is the Express-style error response value
async fn call(ctx: &RequestCtx, host: u16, payload: Value) -> Result<Value, Response<Body>> {
    match host_port::call(host, HOST_PATH, &payload).await {
        Ok(answer) if answer.get("ok") == Some(&Value::Bool(true)) => {
            Ok(answer.get("value").cloned().unwrap_or(Value::Null))
        }
        Ok(_) => Err(host_failed(ctx)),
        Err(error) => {
            if answered_but_failed(&error) {
                Err(host_failed(ctx))
            } else {
                Err(unavailable(ctx))
            }
        }
    }
}

/// Relay the `{ status, body }` the retired handler produced. A handler that
/// threw out of its own `try` (the old `safeErrorHandler` path) carries
/// `threw:true` plus the DTO fields; the front door builds the same envelope
/// with its own request ids, never leaking the thrown message.
fn relay(ctx: &RequestCtx, answer: Value) -> Response<Body> {
    if answer.get("threw") == Some(&Value::Bool(true)) {
        let status = answer.get("status").and_then(Value::as_u64).unwrap_or(500) as u16;
        let code = answer
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("internal_error");
        let message = answer
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("internal_error");
        return express::json(ctx, status, &error_dto(code, message, &[], &ctx.ids), &[]);
    }
    let status = answer.get("status").and_then(Value::as_u64).unwrap_or(500) as u16;
    let body = answer.get("body").cloned().unwrap_or(Value::Null);
    express::json(ctx, status, &body, &[])
}

pub async fn handle(
    app: &Arc<App>,
    route: Route,
    ctx: &RequestCtx,
    body: &Value,
    host: u16,
) -> Response<Body> {
    // Vendor login runs its own subprocess, independently of credential file writes.
    let exclusive =
        route.is_write() && !matches!(route, Route::KimiAuthLogin | Route::ZcodeAuthLogin);
    let _serialized = if exclusive {
        Some(app.account_write.lock().await)
    } else {
        None
    };
    answer(app, ctx, route, body, host).await
}

async fn answer(
    app: &Arc<App>,
    ctx: &RequestCtx,
    route: Route,
    body: &Value,
    host: u16,
) -> Response<Body> {
    if route == Route::Options {
        let allow = account_routes::allow_for(&ctx.path).unwrap_or_default();
        return super::options(ctx, &allow);
    }
    let parts = segments(&ctx.path).unwrap_or_default();

    let mut parameters = Map::new();
    for (name, index) in route.params() {
        let raw = parts.get(*index).copied().unwrap_or("");
        match decoded(ctx, raw) {
            Ok(value) => {
                parameters.insert((*name).to_owned(), Value::String(value));
            }
            Err(response) => return response,
        }
    }
    let parameter = |name: &str| {
        parameters
            .get(name)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned()
    };
    if app.node_enabled && !matches!(route, Route::KimiAuthLogin | Route::ZcodeAuthLogin) {
        return legacy(ctx, host, route, parameters, body).await;
    }
    let response = if let Some(vendor) = official::vendor(route) {
        official::handle(app, route, vendor, parameter("id"), body).await
    } else {
        use Route::*;
        match route {
            ZcodeAuthGet | ZcodeAuthSync | ZcodeAuthPut | ZcodeAuthCheck | ZcodeAuthLogin
            | KimiAuthGet | KimiAuthCheck | KimiAuthPut | KimiAuthLogin => {
                cli_auth::handle(app, route, body.clone()).await
            }
            CliAccountsGet | CliAccountsPost | CliAccountPatch | CliAccountDelete => {
                key_accounts::handle(app, route, parameter("cli"), parameter("id"), body.clone())
                    .await
            }
            ClaudeOauthLogin | CodexOauthLogin | CommandcodeAuthLogin => {
                login_terminal_reply(app, route).await
            }
            ClaudeOauthStatus | CodexOauthStatus => local_oauth_status(app, route).await,
            CommandcodeAuthStatus => commandcode_status(app).await,
            _ => unreachable!("account and OPTIONS routes handled separately"),
        }
    };
    match response {
        Ok((status, body)) => express::json(ctx, status, &body, &[]),
        Err(_) => express::error(ctx, 500, "account route failed"),
    }
}

async fn legacy(
    ctx: &RequestCtx,
    host: u16,
    route: Route,
    mut payload: Map<String, Value>,
    body: &Value,
) -> Response<Body> {
    let Some(op) = route.op() else {
        return express::error(ctx, 500, "native route has no host op");
    };
    payload.insert("op".into(), json!(op));
    payload.insert("method".into(), json!(ctx.method.as_str()));
    // `body` is what `express::json_body` parsed: `{}` when body-parser would
    // have left `req.body` empty, `Value::Null` for a JSON `null`. The host sets
    // `req.body = payload.body`, so the retired handler sees the same value —
    // including the `req.body.providerId` TypeError that a JSON `null` causes.
    payload.insert("body".into(), body.clone());

    match call(ctx, host, Value::Object(payload)).await {
        Ok(answer) => relay(ctx, answer),
        Err(response) => response,
    }
}

async fn login_terminal_reply(app: &Arc<App>, route: Route) -> Result<Reply, String> {
    let cli = match route {
        Route::ClaudeOauthLogin => "claude",
        Route::CodexOauthLogin => "codex",
        Route::CommandcodeAuthLogin => "commandcode",
        _ => unreachable!("validated login terminal route"),
    };
    let no_directory = "no directory available";
    let add_directory = "请先添加一个项目目录，再打开登录终端。";
    let result = match super::session_routes::open_login_terminal(app, cli).await {
        Ok(result) => result,
        Err(message) if cli == "commandcode" && message == no_directory => {
            return Ok(error(409, add_directory));
        }
        Err(_) if cli == "commandcode" => {
            return Ok(error(500, "无法打开 Command Code 登录终端。"));
        }
        Err(message) => {
            let message = multicc_core::public_safety::public_error(
                Some(&message),
                "login session unavailable",
            );
            return Ok(error(500, &message));
        }
    };
    let Some(session_id) = result["sessionId"]
        .as_str()
        .filter(|id| !id.is_empty() && result["ok"] != false)
    else {
        if cli == "commandcode" && result["error"] == no_directory {
            return Ok(error(409, add_directory));
        }
        let message = if cli == "commandcode" {
            "无法创建 Command Code 登录终端。".to_owned()
        } else {
            multicc_core::public_safety::public_error(
                result["error"].as_str(),
                "login session unavailable",
            )
        };
        return Ok(error(500, &message));
    };
    let mut dto = json!({"ok":true,"sessionId":session_id,"reused":result["reused"]==true});
    match cli {
        "claude" => {
            dto["hint"] = json!("在打开的终端里完成 Claude 登录，登录成功后该终端会自动关闭")
        }
        "codex" => dto["hint"] = json!("在打开的终端里完成浏览器登录，登录后 multicc 会自动恢复"),
        _ => {}
    }
    Ok((200, dto))
}

async fn local_oauth_status(app: &Arc<App>, route: Route) -> Result<Reply, String> {
    let vendor = if route == Route::ClaudeOauthStatus {
        Vendor::Claude
    } else {
        Vendor::Codex
    };
    let observed = refresh::status(app, vendor, "");
    let outcome = &observed["lastOutcome"]["outcome"];
    let needs =
        observed["needsLogin"].is_object() || (vendor == Vendor::Claude && outcome == "failed");
    let mut result = json!({"ok":true,"enabled":observed["enabled"].as_bool().unwrap_or_else(|| refresh::enabled(vendor)),
        "needsLogin":needs,"lastOutcome":outcome,
        "consecutiveFailures":observed["consecutiveFailures"].as_i64().unwrap_or(0)});
    if vendor == Vendor::Codex {
        result["needsLoginSince"] = observed["needsLogin"]["since"].clone();
        result["retryAfter"] = observed["retryAfter"].clone();
        result["loginCommand"] = json!(needs.then_some("codex login"));
    } else {
        let exists = super::directory_list::read_records(app, |tables| {
            tables.sessions.get(&"claude-auth-login".into()).is_some()
        })
        .await?;
        result["loginSessionId"] = json!(exists.then_some("claude-auth-login"));
        result["loginCommand"] = json!(needs.then_some("claude auth login"));
    }
    Ok((200, result))
}

async fn commandcode_status(app: &App) -> Result<Reply, String> {
    let home = app.home_dir.clone();
    blocking(move || {
        let file = match std::env::var("COMMANDCODE_API_ENV").ok().as_deref() {
            Some("local") => "auth.local.json",
            Some("staging") => "auth.staging.json",
            _ => "auth.json",
        };
        let value = multicc_core::provider_store::read(&home.join(".commandcode").join(file)).ok().flatten().unwrap_or_default();
        let saved = value["apiKey"].as_str().is_some_and(|key| !key.trim().is_empty());
        let user: String = value["userName"].as_str().filter(|_| saved).unwrap_or_default().chars()
            .filter(|ch| *ch >= ' ' && *ch != '\x7f').collect();
        let user = multicc_core::js::JsString::from(user.as_str()).slice_units(0, 120);
        let environment = std::env::var("COMMAND_CODE_API_KEY").is_ok_and(|key| !key.trim().is_empty());
        Ok((200, json!({"ok":true,"credentialSaved":saved,"userName":user.to_string_lossy(),"environmentKey":environment})))
    }).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claim_delegates_to_the_kernel() {
        assert_eq!(
            claim(&Method::GET, "/api/claude/accounts"),
            Some(Route::ClaudeAccountsGet)
        );
        assert_eq!(
            claim(&Method::DELETE, "/api/codex/accounts/c1"),
            Some(Route::CodexAccountDelete)
        );
        assert_eq!(
            claim(&Method::PUT, "/api/kimi/auth"),
            Some(Route::KimiAuthPut)
        );
        assert_eq!(
            claim(&Method::POST, "/api/zcode/auth/login"),
            Some(Route::ZcodeAuthLogin)
        );
        assert_eq!(claim(&Method::GET, "/api/claude/models"), None);
    }

    #[test]
    fn options_share_matches_the_kernel() {
        assert_eq!(
            options_share("/api/claude/accounts").as_deref(),
            Some("GET,HEAD,POST")
        );
        assert_eq!(
            options_share("/api/cli-accounts/claude/k1").as_deref(),
            Some("PATCH,DELETE")
        );
        assert_eq!(options_share("/api/claude/models"), None);
    }

    #[test]
    fn vendor_login_paths_advertise_post() {
        assert_eq!(
            options_share("/api/zcode/auth/login").as_deref(),
            Some("POST")
        );
        assert_eq!(
            options_share("/api/kimi/auth/login").as_deref(),
            Some("POST")
        );
    }
}

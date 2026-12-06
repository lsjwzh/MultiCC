//! WorkBuddy (`codebuddy`) multi-account HTTP routes under `/api/codebuddy/accounts*`.

use std::sync::Arc;

use axum::{
    body::Body,
    http::{Method, Response},
};
use multicc_core::codebuddy_accounts as store;
use serde_json::{json, Value};

use crate::app::{
    express::{self, RequestCtx},
    App,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    List,
    Create,
    ImportLocal,
    Deactivate,
    Activate,
    Login,
    Update,
    Delete,
}

fn segments(path: &str) -> Option<Vec<&str>> {
    let rest = path.strip_prefix("/api/codebuddy/accounts")?;
    if rest.is_empty() || rest == "/" {
        return Some(Vec::new());
    }
    let rest = rest.strip_prefix('/')?;
    let parts: Vec<&str> = rest.trim_end_matches('/').split('/').collect();
    if parts.iter().any(|s| s.is_empty()) {
        return None;
    }
    Some(parts)
}

pub fn claim(method: &Method, path: &str) -> Option<Route> {
    let parts = segments(path)?;
    match (method.as_str(), parts.as_slice()) {
        ("GET" | "HEAD", []) => Some(Route::List),
        ("POST", []) => Some(Route::Create),
        ("POST", ["import"]) => Some(Route::ImportLocal),
        ("POST", ["deactivate"]) => Some(Route::Deactivate),
        ("POST", [_, "activate"]) => Some(Route::Activate),
        ("POST", [_, "login"]) => Some(Route::Login),
        ("PATCH", [_]) => Some(Route::Update),
        ("DELETE", [_]) => Some(Route::Delete),
        _ => None,
    }
}

fn id_param(path: &str) -> String {
    segments(path)
        .and_then(|parts| parts.first().copied())
        .and_then(super::download::decode_uri_component)
        .unwrap_or_default()
}

pub fn options_share(path: &str) -> Option<String> {
    let parts = segments(path)?;
    match parts.as_slice() {
        [] => Some("GET,HEAD,POST".into()),
        ["import" | "deactivate"] | [_, "activate" | "login"] => Some("POST".into()),
        [_] => Some("PATCH,DELETE".into()),
        _ => None,
    }
}

async fn blocking<T, F>(f: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| e.to_string())?
}

pub async fn handle(
    app: &Arc<App>,
    ctx: &RequestCtx,
    route: Route,
    body: &Value,
) -> Response<Body> {
    let home = app.home_dir.clone();
    match route {
        Route::List => match blocking(move || Ok(store::list_snapshot(&home))).await {
            Ok(snap) => express::json(ctx, 200, &snap, &[]),
            Err(err) => express::error(ctx, 500, &err),
        },
        Route::Create => {
            let label = body["label"].as_str().unwrap_or("").to_owned();
            let api_key = body["apiKey"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            match blocking(move || {
                let account = match api_key {
                    Some(key) => store::create_api_key_account(&home, &label, &key)?,
                    None => store::create_oauth_account(&home, &label)?,
                };
                let mut snap = store::list_snapshot(&home);
                snap["account"] = account;
                Ok(snap)
            })
            .await
            {
                Ok(snap) => express::json(ctx, 201, &snap, &[]),
                Err(err) => express::json(ctx, 400, &json!({ "error": err }), &[]),
            }
        }
        Route::ImportLocal => {
            let label = body["label"].as_str().unwrap_or("").to_owned();
            match blocking(move || {
                let account = store::import_local_account(&home, &label)?;
                let mut snap = store::list_snapshot(&home);
                snap["account"] = account;
                Ok(snap)
            })
            .await
            {
                Ok(snap) => express::json(ctx, 201, &snap, &[]),
                Err(err) => express::json(ctx, 400, &json!({ "error": err }), &[]),
            }
        }
        Route::Deactivate => match blocking(move || {
            store::set_active(&home, None)?;
            Ok(store::list_snapshot(&home))
        })
        .await
        {
            Ok(snap) => express::json(ctx, 200, &snap, &[]),
            Err(err) => express::json(ctx, 400, &json!({ "error": err }), &[]),
        },
        Route::Activate => {
            let id = id_param(&ctx.path);
            match blocking(move || {
                store::set_active(&home, Some(&id))?;
                Ok(store::list_snapshot(&home))
            })
            .await
            {
                Ok(snap) => express::json(ctx, 200, &snap, &[]),
                Err(err) => express::json(ctx, 404, &json!({ "error": err }), &[]),
            }
        }
        Route::Login => {
            let id = id_param(&ctx.path);
            let target = (!id.is_empty() && id != "local").then_some(id);
            let spec = blocking(move || store::login_env_for_account(&home, target.as_deref())).await;
            let (label, login_env) = match spec {
                Ok(pair) => pair,
                Err(err) => return express::json(ctx, 400, &json!({ "error": err }), &[]),
            };
            match super::session_routes::open_codebuddy_login_terminal(app, &label, Some(login_env))
                .await
            {
                Ok(payload) => express::json(ctx, 200, &payload, &[]),
                Err(err) => express::json(ctx, 400, &json!({ "error": err }), &[]),
            }
        }
        Route::Update => {
            let id = id_param(&ctx.path);
            let label = body.get("label").and_then(Value::as_str).map(str::to_owned);
            let api_key = body
                .get("apiKey")
                .and_then(Value::as_str)
                .map(str::to_owned);
            match blocking(move || {
                let account =
                    store::update_account(&home, &id, label.as_deref(), api_key.as_deref())?;
                let mut snap = store::list_snapshot(&home);
                snap["account"] = account;
                Ok(snap)
            })
            .await
            {
                Ok(snap) => express::json(ctx, 200, &snap, &[]),
                Err(err) => express::json(ctx, 400, &json!({ "error": err }), &[]),
            }
        }
        Route::Delete => {
            let id = id_param(&ctx.path);
            let check_home = home.clone();
            let check_id = id.clone();
            let exists = blocking(move || Ok(store::has_account(&check_home, &check_id)))
                .await
                .unwrap_or(false);
            if !exists {
                return express::json(ctx, 404, &json!({ "error": "账号不存在" }), &[]);
            }
            let released = match super::session_routes::release_cli_account_references(
                app,
                "codebuddy",
                &id,
            )
            .await
            {
                Ok(count) => count,
                Err(err) => return express::error(ctx, 500, &err),
            };
            match blocking(move || {
                store::delete_account(&home, &id)?;
                let mut snap = store::list_snapshot(&home);
                snap["releasedSessions"] = json!(released);
                Ok(snap)
            })
            .await
            {
                Ok(snap) => express::json(ctx, 200, &snap, &[]),
                Err(err) => express::error(ctx, 500, &err),
            }
        }
    }
}

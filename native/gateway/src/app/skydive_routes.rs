use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use axum::body::Body;
use axum::http::{Method, Response};
use multicc_core::vault_store::{AuditContext, FileVault};
use serde_json::{json, Value};

use super::express::{self, RequestCtx};
use super::App;
use crate::skydive::config::{ConfigView, SkydiveConfig};
use crate::skydive::drivers::{dashscope_omni, volc_realtime};
use crate::skydive::executor;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    Readiness,
    ConfigGet,
    ConfigPut,
    Probe,
}

pub fn claim(method: &Method, path: &str) -> Option<Route> {
    let path = path.strip_suffix('/').unwrap_or(path);
    match (method.as_str(), path) {
        ("GET" | "HEAD", "/api/skydive/readiness") => Some(Route::Readiness),
        ("GET" | "HEAD", "/api/skydive/config") => Some(Route::ConfigGet),
        ("PUT", "/api/skydive/config") => Some(Route::ConfigPut),
        ("POST", "/api/skydive/probe") => Some(Route::Probe),
        _ => None,
    }
}

fn audit() -> AuditContext<'static> {
    AuditContext {
        source: "skydive",
        session_id: None,
        turn_id: None,
        task_id: None,
    }
}

pub(crate) async fn reveal(vault: Arc<FileVault>, name: String) -> Option<String> {
    tokio::task::spawn_blocking(move || {
        vault
            .reveal(audit(), &name)
            .ok()
            .map(|v| v.to_string_lossy().trim().to_owned())
            .filter(|v| !v.is_empty())
    })
    .await
    .ok()
    .flatten()
}

pub(crate) async fn reveal_opt(vault: Option<Arc<FileVault>>, name: String) -> Option<String> {
    match vault {
        Some(vault) => reveal(vault, name).await,
        None => None,
    }
}

async fn resolve_reused_secret(vault: Option<Arc<FileVault>>, reuse_id: &str) -> Option<String> {
    if let Some(env_name) = reuse_id.strip_prefix("env:") {
        return std::env::var(env_name)
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty());
    }
    let name = reuse_id.strip_prefix("vault:").unwrap_or(reuse_id);
    reveal_opt(vault, name.to_owned()).await
}

fn config_payload(view: &ConfigView) -> Value {
    let mut map = serde_json::to_value(view)
        .ok()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    let nested = Value::Object(map.clone());
    map.insert("ok".to_owned(), Value::Bool(true));
    map.insert("config".to_owned(), nested);
    Value::Object(map)
}

async fn refresh_secret_flags(vault: Option<Arc<FileVault>>, cfg: &mut SkydiveConfig) {
    cfg.dashscope_key_configured = reveal_opt(vault.clone(), cfg.dashscope_secret_name.clone())
        .await
        .is_some();
    cfg.volc_realtime_configured = reveal_opt(vault.clone(), cfg.volc_access_secret_name.clone())
        .await
        .is_some()
        && reveal_opt(vault.clone(), cfg.volc_app_secret_name.clone())
            .await
            .is_some();
    cfg.grounding_key_configured = reveal_opt(vault, cfg.grounding_secret_name.clone())
        .await
        .is_some();
}

async fn readiness(app: &App, ctx: &RequestCtx) -> Response<Body> {
    let state = app.skydive.clone();
    let mut current = state.config_view().await;
    let vault = app.auth.local_vault();
    refresh_secret_flags(vault.clone(), &mut current.config).await;

    let agent_path = std::env::var_os("MULTICC_AGENT_SOCK")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| app.home_dir.join(".multicc/agent/agent.sock"));
    let status = executor::agent_status(app)
        .await
        .ok()
        .unwrap_or_else(|| json!({}));
    let status_ok = status.get("ok") == Some(&Value::Bool(true));
    let features = status.get("features").cloned().unwrap_or_else(|| json!({}));
    let accessibility = status
        .get("accessibility")
        .or_else(|| status.pointer("/permissions/accessibility"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let screen_recording = status
        .get("screenRecording")
        .or_else(|| status.pointer("/permissions/screenRecording"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let lid_guard = status
        .pointer("/lidGuard/enabled")
        .and_then(Value::as_bool)
        .or_else(|| {
            status
                .pointer("/lidGuard/supported")
                .and_then(Value::as_bool)
        })
        .or_else(|| status.pointer("/lidGuard/active").and_then(Value::as_bool))
        .or_else(|| {
            status
                .get("lidGuard")
                .and_then(|v| v.as_bool().or_else(|| v.is_object().then_some(true)))
        })
        .or_else(|| features.get("lidGuard").and_then(Value::as_bool))
        .unwrap_or(false);
    let unlock_password = status
        .get("unlockPassword")
        .or_else(|| features.get("unlockPassword"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let installed = status_ok
        || agent_path.exists()
        || Path::new("/Applications/MultiCC Agent.app").exists()
        || app.home_dir.join("Applications/MultiCC Agent.app").exists();
    let running = status_ok || agent_path.exists();

    let agent = json!({
        "installed": installed,
        "running": running,
        "accessibility": accessibility,
        "screenRecording": screen_recording,
        "ocr": features.get("ocr").and_then(Value::as_bool).unwrap_or(false),
        "frameTap": features.get("frameTap").and_then(Value::as_bool).unwrap_or(false),
        "lidGuard": lid_guard,
        "unlockPassword": unlock_password,
    });

    let mut missing = Vec::new();
    if current.config.omni_provider == "dashscope" && !current.config.dashscope_key_configured {
        missing.push("api_key");
    }
    if current.config.omni_provider == "volcengine" && !current.config.volc_realtime_configured {
        missing.push("api_key");
    }
    if !running {
        missing.push("agent_offline");
    }
    if !screen_recording {
        missing.push("screen_recording");
    }
    if !accessibility {
        missing.push("accessibility");
    }
    let credentials = state.credentials(vault).await;
    let usage = state.usage.lock().await.clone();
    express::json(
        ctx,
        200,
        &json!({
            "ok": true,
            "ready": missing.is_empty(),
            "missing": missing,
            "agent": agent,
            "config": current,
            "reusableCredentials": credentials,
            "usage": usage,
            "groundingConfigured": current.config.grounding_key_configured,
        }),
        &[],
    )
}

async fn config_get(app: &App, ctx: &RequestCtx) -> Response<Body> {
    let mut view = app.skydive.config_view().await;
    refresh_secret_flags(app.auth.local_vault(), &mut view.config).await;
    express::json(ctx, 200, &config_payload(&view), &[])
}

async fn config_put(app: &App, ctx: &RequestCtx, body: &Value) -> Response<Body> {
    let old = app.skydive.config.lock().await.clone();
    let mut next = old.clone();
    if let Some(object) = body.as_object() {
        let mut merged = serde_json::to_value(&old).unwrap_or_else(|_| json!({}));
        for (key, value) in object {
            if key != "secrets" && key != "reuseCredentialId" {
                merged[key] = value.clone();
            }
        }
        match serde_json::from_value::<SkydiveConfig>(merged) {
            Ok(config) => next = config,
            Err(error) => {
                return express::json(
                    ctx,
                    400,
                    &json!({"ok":false,"error":error.to_string()}),
                    &[],
                )
            }
        }
        if let Some(secrets) = object.get("secrets").and_then(Value::as_object) {
            let Some(vault) = app.auth.local_vault() else {
                return express::json(
                    ctx,
                    503,
                    &json!({"ok":false,"error":"authentication runtime unavailable"}),
                    &[],
                );
            };
            for (key, name) in [
                ("dashscopeApiKey", next.dashscope_secret_name.as_str()),
                ("volcAppId", next.volc_app_secret_name.as_str()),
                ("volcAccessKey", next.volc_access_secret_name.as_str()),
                ("groundingApiKey", next.grounding_secret_name.as_str()),
            ] {
                if let Some(value) = secrets
                    .get(key)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                {
                    if let Err(error) = app.skydive.store_secret(vault.clone(), name, value).await {
                        return express::json(ctx, 400, &json!({"ok":false,"error":error}), &[]);
                    }
                }
            }
        }
        if let Some(id) = object
            .get("reuseCredentialId")
            .and_then(Value::as_str)
            .filter(|v| !v.trim().is_empty())
        {
            let Some(vault) = app.auth.local_vault() else {
                return express::json(
                    ctx,
                    503,
                    &json!({"ok":false,"error":"authentication runtime unavailable"}),
                    &[],
                );
            };
            if let Some(value) = resolve_reused_secret(Some(vault.clone()), id).await {
                let target = if next.omni_provider == "volcengine" {
                    next.volc_access_secret_name.clone()
                } else {
                    next.dashscope_secret_name.clone()
                };
                if let Err(error) = app.skydive.store_secret(vault, &target, &value).await {
                    return express::json(ctx, 400, &json!({"ok":false,"error":error}), &[]);
                }
            }
        }
    }
    refresh_secret_flags(app.auth.local_vault(), &mut next).await;
    match app.skydive.save_config(next).await {
        Ok(view) => express::json(ctx, 200, &config_payload(&view), &[]),
        Err(error) => express::json(ctx, 500, &json!({"ok":false,"error":error}), &[]),
    }
}

async fn probe(app: &App, ctx: &RequestCtx, body: &Value) -> Response<Body> {
    let config = app.skydive.config_view().await.config;
    let provider = body
        .get("omniProvider")
        .or_else(|| body.get("provider"))
        .and_then(Value::as_str)
        .filter(|v| !v.trim().is_empty())
        .unwrap_or(&config.omni_provider);
    let model = body
        .get("omniModel")
        .or_else(|| body.get("model"))
        .and_then(Value::as_str)
        .filter(|v| !v.trim().is_empty())
        .unwrap_or(&config.omni_model)
        .to_owned();
    let vault = app.auth.local_vault();
    let reused = match body
        .get("reuseCredentialId")
        .and_then(Value::as_str)
        .filter(|v| !v.trim().is_empty())
    {
        Some(id) => resolve_reused_secret(vault.clone(), id).await,
        None => None,
    };
    let started = Instant::now();
    let result = if provider == "volcengine" {
        let app_id = match body
            .pointer("/secrets/volcAppId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            Some(value) => Some(value.to_owned()),
            None => reveal_opt(vault.clone(), config.volc_app_secret_name.clone()).await,
        };
        let access = match body
            .pointer("/secrets/volcAccessKey")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            Some(value) => Some(value.to_owned()),
            None => match reused {
                Some(v) => Some(v),
                None => reveal_opt(vault.clone(), config.volc_access_secret_name.clone()).await,
            },
        };
        volc_realtime::probe(
            &model,
            app_id.as_deref().unwrap_or_default(),
            access.as_deref().unwrap_or_default(),
        )
        .await
    } else {
        let key = match body
            .pointer("/secrets/dashscopeApiKey")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            Some(value) => Some(value.to_owned()),
            None => match reused {
                Some(v) => Some(v),
                None => reveal_opt(vault.clone(), config.dashscope_secret_name.clone()).await,
            },
        };
        dashscope_omni::probe(&model, key.as_deref().unwrap_or_default()).await
    };
    match result {
        Ok(latency) => {
            let mut updated = app.skydive.config.lock().await.clone();
            updated.last_verified_at = Some(chrono::Utc::now().to_rfc3339());
            let _ = app.skydive.save_config(updated).await;
            express::json(
                ctx,
                200,
                &json!({
                    "ok": true,
                    "provider": provider,
                    "model": model,
                    "latencyMs": latency,
                    "errorCode": null,
                    "message": "连接成功",
                }),
                &[],
            )
        }
        Err(code) => express::json(
            ctx,
            200,
            &json!({
                "ok": false,
                "provider": provider,
                "model": model,
                "latencyMs": started.elapsed().as_millis() as u64,
                "errorCode": code,
                "message": probe_message(code),
            }),
            &[],
        ),
    }
}

fn probe_message(code: &str) -> &'static str {
    match code {
        "missing_key" => "尚未配置密钥",
        "invalid_key" => "密钥无效或上游拒绝了认证",
        "network_timeout" => "上游连接超时",
        "model_not_enabled" => "账号尚未开通该 Realtime 模型",
        "quota_exceeded" => "上游额度已用尽",
        _ => "上游连接失败",
    }
}

pub async fn handle(app: &App, route: Route, ctx: &RequestCtx, body: &Value) -> Response<Body> {
    match route {
        Route::Readiness => readiness(app, ctx).await,
        Route::ConfigGet => config_get(app, ctx).await,
        Route::ConfigPut => config_put(app, ctx, body).await,
        Route::Probe => probe(app, ctx, body).await,
    }
}

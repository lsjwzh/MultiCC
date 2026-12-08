//! The host-and-system-operations route cluster retired from
//! `src/routes/{server-restart-route,update-route,developer-tools,
//! macos-privacy,ops-terminal,host-write,host-power,skill-sync,doctor,
//! env-doctor}.js` — the 40 routes listed in
//! [`multicc_core::host_ops_routes`].
//!
//! Path matching, body parsing and session guards are shared with the other
//! gateway routes. The Rust runtime owns host lifecycle, power, system
//! settings, diagnosis, developer tools, Agent installers, the operations
//! terminal and standalone updates. Explicit Node mode uses the existing host
//! port for these operations.
//!
//! Locality is decided here, on the real client address, and passed to the
//! host as one boolean. The Node child sees every host-port call as loopback
//! (`host_port::call` writes `PROXY TCP4 127.0.0.1 127.0.0.1`), so the retired
//! `isLocal(req)` checks would otherwise always be true.
//!
//! Every mutating op is serialized behind [`App::host_ops_write`] so the
//! single-threaded Node event-loop semantics survive.

// Express refusals are values here (`Err(Response)`), so the error variant is a
// full response body; the same shape is allowed elsewhere in the workspace.
#![allow(clippy::result_large_err)]

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Method, Response};
use multicc_core::auth_runtime::Snapshot;
pub use multicc_core::host_ops_routes::Route;
use multicc_core::host_ops_routes::{self, segments, BodyParser};
use multicc_core::http_gate::{self, is_private_network_address, query_string, query_value};
use serde_json::{json, Map, Value};

use crate::app::express::{self, RequestCtx};
use crate::app::session_admin::guard_native;
use crate::app::App;
mod agent_install;
mod developer_tools;
pub(crate) mod ops_terminal;
use crate::terminal::ops;

/// Run the Agent install/update policy at standalone startup. The App stores
/// its installer state and drains any admitted job during shutdown.
pub async fn ensure_agent_on_start(app: &App) -> Value {
    agent_install::ensure_on_start(app).await
}

/// Shared resolver for native Git consumers, including the portable macOS copy
/// installed while the gateway is already running.
pub async fn resolve_git_executable(home: &std::path::Path) -> Option<std::path::PathBuf> {
    developer_tools::toolchain(home).await.git
}

pub fn claim(method: &Method, path: &str) -> Option<Route> {
    host_ops_routes::claim(method.as_str(), path)
}

/// This cluster's own share of Express's automatic `OPTIONS` `Allow` for the
/// front-door union (`super::OPTIONS_SOURCES`).
pub fn options_share(path: &str) -> Option<String> {
    host_ops_routes::options_share(path)
}

/// `decodeURIComponent` for one parameter; `None` is Express's 400.
fn decoded(ctx: &RequestCtx, raw: &str) -> Result<String, Response<Body>> {
    super::download::decode_uri_component(raw)
        .ok_or_else(|| express::error(ctx, 400, "Failed to decode param"))
}

fn unavailable(ctx: &RequestCtx) -> Response<Body> {
    express::json(
        ctx,
        503,
        &json!({
            "error": "宿主与系统操作接口尚未就绪，请更新原生模块",
            "code": "rust_backend_unavailable",
        }),
        &[],
    )
}

fn host_failed(ctx: &RequestCtx) -> Response<Body> {
    express::error(ctx, 500, "host operation failed")
}

/// Doctor services own jobs, probes and cancellation in the live host. Only
/// their arguments and results cross the port. Keep request fields that were
/// actually present so absence and JSON null remain distinct.
fn doctor_input(route: &Route, params: &Map<String, Value>, body: &Value) -> Option<Value> {
    let mut input = Map::new();
    match route {
        Route::EnvDoctorStart => {
            for field in ["error", "path", "fix", "recent", "lang"] {
                if let Some(value) = body.get(field) {
                    input.insert(field.to_string(), value.clone());
                }
            }
        }
        Route::SessionDoctorStart => {
            input.insert("sessionId".into(), params.get("id")?.clone());
            input.insert("autofix".into(), Value::Bool(body["autofix"] == true));
            if let Some(note) = body.get("note") {
                input.insert("note".into(), note.clone());
            }
        }
        Route::SessionDoctorList => return params.get("id").cloned(),
        Route::DoctorRun | Route::DoctorCancel | Route::EnvDoctorRun | Route::EnvDoctorCancel => {
            return params.get("runId").cloned();
        }
        _ => return None,
    }
    Some(Value::Object(input))
}

fn doctor_response(ctx: &RequestCtx, route: &Route, answer: Value) -> Response<Body> {
    use multicc_core::js::serde::truthy;
    let result = &answer["result"];
    let (status, body) = match route {
        Route::EnvDoctorStart | Route::SessionDoctorStart if result.is_null() => {
            return host_failed(ctx);
        }
        Route::EnvDoctorStart | Route::SessionDoctorStart if !truthy(&result["ok"]) => {
            let mut body = json!({ "ok": false });
            if matches!(route, Route::EnvDoctorStart) {
                if let Some(code) = result.get("code") {
                    body["code"] = code.clone();
                }
            }
            if let Some(error) = result.get("error") {
                body["error"] = error.clone();
            }
            (result["status"].as_u64().unwrap_or(400) as u16, body)
        }
        Route::EnvDoctorStart | Route::SessionDoctorStart => (200, result.clone()),
        Route::DoctorRun if !truthy(result) => (404, json!({"error": "doctor run not found"})),
        Route::EnvDoctorRun if !truthy(result) => (
            404,
            json!({"ok": false, "code": "NOT_FOUND", "error": "diagnosis not found"}),
        ),
        Route::DoctorRun => (200, json!({ "run": result })),
        Route::EnvDoctorRun => (200, json!({ "ok": true, "run": result })),
        Route::SessionDoctorList | Route::DoctorCancel | Route::EnvDoctorCancel => {
            let key = if matches!(route, Route::SessionDoctorList) {
                "runs"
            } else {
                "ok"
            };
            let mut body = json!({});
            if let Some(value) = answer.get("result") {
                body[key] = value.clone();
            }
            (200, body)
        }
        _ => unreachable!("only doctor operations carry a service result"),
    };
    express::json(ctx, status, &body, &[])
}

/// `publicSessionAccessGuard`'s internal execution-slot refusal for the two
/// `/api/sessions/:id/doctor` routes — before the handler and before OPTIONS,
/// exactly like the `app.use` mount it replaces.
async fn guarded(
    app: &App,
    ctx: &RequestCtx,
    index: usize,
    parts: &[&str],
) -> Option<Response<Body>> {
    let raw_id = parts.get(index).copied().unwrap_or("");
    let id = match decoded(ctx, raw_id) {
        Ok(id) => id,
        Err(response) => return Some(response),
    };
    let found = match guard_native(app, &id).await {
        Ok(found) => found,
        Err(_) => return Some(unavailable(ctx)),
    };
    found
        .internal
        .then(|| super::session_admin::guarded_404(ctx, false))
}

pub async fn handle(
    app: &Arc<App>,
    route: Route,
    ctx: &RequestCtx,
    body: Body,
    peer: &str,
    snapshot: &Snapshot,
) -> Response<Body> {
    // Node's `gate('peer')` runs for every path, public ones included.
    if app.lan_only && !is_private_network_address(peer) {
        return express::json(
            ctx,
            403,
            &http_gate::public_peer_rejected_dto(&ctx.ids),
            &[],
        );
    }
    if let Some(refusal) = app.gate(ctx, peer, snapshot).await {
        return refusal;
    }

    let parts = segments(&ctx.path).unwrap_or_default();
    let guard_segment = match route {
        Route::Options { guard_segment, .. } => guard_segment,
        _ => host_ops_routes::guard_index(&parts),
    };
    if let Some(index) = guard_segment {
        if let Some(refusal) = guarded(app, ctx, index, &parts).await {
            return refusal;
        }
    }

    let serialized = if route.is_write() {
        Some(app.host_ops_write.clone().lock_owned().await)
    } else {
        None
    };

    if let Route::Options { allow, .. } = route {
        return super::options(ctx, allow);
    }

    // Every route in this cluster sits after the global `express.json`.
    let request_body = match route.body_parser() {
        BodyParser::Global => match express::json_body(ctx, body, express::JSON_LIMIT).await {
            Ok(value) => value,
            Err(error) => return express::error(ctx, error.status, error.reason),
        },
    };

    let local = http_gate::is_local_request(peer, &ctx.headers);
    let offset = |value: f64| {
        if value.is_finite() && value > 0.0 {
            value as u64
        } else {
            0
        }
    };
    match route {
        Route::SettingsNotify => {
            return super::notification_reads::save(app, ctx, request_body).await;
        }
        Route::SettingsTunnel => {
            return super::tunnel_settings::save(
                app,
                ctx,
                request_body,
                serialized.expect("settings POST holds the host write lock"),
            )
            .await;
        }
        Route::TunnelRestart => {
            let raw = parts.get(2).copied().unwrap_or("");
            let provider = match decoded(ctx, raw) {
                Ok(provider) => provider,
                Err(response) => return response,
            };
            return match super::tunnel_settings::restart_provider(app, &provider).await {
                Ok(result) => express::json(ctx, 200, &result, &[]),
                Err((status, message)) => {
                    let error_code = if message == "unknown provider" {
                        "unknown provider"
                    } else {
                        "tunnel_restart_failed"
                    };
                    express::json(
                        ctx,
                        status,
                        &json!({
                            "ok": false,
                            "error": error_code,
                            "message": message,
                        }),
                        &[],
                    )
                }
            };
        }
        Route::TunnelSakurafrpPublicUrl => {
            if !local {
                return express::json(ctx, 403, &json!({ "error": "仅可在本机修改" }), &[]);
            }
            return match super::tunnel_settings::set_sakurafrp_public_url(app, &request_body).await
            {
                Ok(result) => express::json(ctx, 200, &result, &[]),
                Err((status, detail)) => {
                    let known_reason = matches!(
                        detail.as_str(),
                        "no_token"
                            | "no_tunnel"
                            | "bound_domain_required"
                            | "underivable"
                            | "api_error"
                    );
                    let reason = if known_reason {
                        detail.as_str()
                    } else {
                        "invalid_url"
                    };
                    express::json(
                        ctx,
                        status,
                        &json!({
                            "ok": false,
                            "reason": reason,
                            "error": detail,
                            "message": detail,
                        }),
                        &[],
                    )
                }
            };
        }
        Route::TunnelFunnel => {
            return match super::tunnel_settings::toggle_funnel(app, &request_body).await {
                Ok(result) => express::json(ctx, 200, &result, &[]),
                Err((status, message)) => express::json(
                    ctx,
                    status,
                    &json!({
                        "ok": false,
                        "error": message,
                        "message": message,
                    }),
                    &[],
                ),
            };
        }
        Route::SkillSyncStatus => {
            return express::json(ctx, 200, &super::skill_sync_native::status(app).await, &[]);
        }
        Route::SkillSyncRun => {
            return match super::skill_sync_native::run(app, &request_body).await {
                Ok(result) => {
                    express::json(ctx, 200, &json!({ "ok": true, "result": result }), &[])
                }
                Err(err) if err == "SKILL_SYNC_RUNNING" => express::json(
                    ctx,
                    409,
                    &json!({ "ok": false, "error": "sync already running" }),
                    &[],
                ),
                Err(err) => express::json(ctx, 500, &json!({ "ok": false, "error": err }), &[]),
            };
        }
        Route::SettingsAccessToken => {
            if !local {
                return express::json(
                    ctx,
                    403,
                    &json!({ "error": "访问密码仅可在本机 (localhost) 打开本页时修改" }),
                    &[],
                );
            }
            let Some(raw) = request_body.get("token").and_then(Value::as_str) else {
                return express::json(ctx, 400, &json!({ "error": "无有效改动" }), &[]);
            };
            if raw.contains("****")
                || raw.contains(['\r', '\n', '\0'])
                || multicc_core::js::string::utf16_len(raw) > 4096
            {
                return express::json(ctx, 400, &json!({ "error": "无有效改动" }), &[]);
            }
            let token = multicc_core::js::string::js_trim(raw).to_owned();
            if token.is_empty()
                && (app.allow_remote
                    || match super::tunnel_settings::public_enabled(app).await {
                        Ok(enabled) => enabled,
                        Err(_) => return express::error(ctx, 500, "cannot read tunnel settings"),
                    })
            {
                return express::json(
                    ctx,
                    400,
                    &json!({ "error": "当前已允许远程/公网访问，请先关闭外网入口再清空 ACCESS_TOKEN" }),
                    &[],
                );
            }
            if let Err(reason) = multicc_core::auth_runtime::AuthRuntime::validate_secret(&token) {
                return express::json(ctx, 400, &json!({ "error": reason }), &[]);
            }
            let env_path = multicc_core::dotenv::config_path(&app.package_root);
            let previous = snapshot.secret.clone();
            let next_token = token.clone();
            let persisted = tokio::task::spawn_blocking(move || {
                super::notification_reads::persist_env(&env_path, &[("ACCESS_TOKEN", &next_token)])
            })
            .await;
            if !matches!(persisted, Ok(Ok(()))) {
                return express::error(ctx, 500, "access token persistence failed");
            }
            if let Err(reason) = app.auth.set_local_secret(token.clone()) {
                let rollback_path = multicc_core::dotenv::config_path(&app.package_root);
                let _ = tokio::task::spawn_blocking(move || {
                    super::notification_reads::persist_env(
                        &rollback_path,
                        &[("ACCESS_TOKEN", &previous)],
                    )
                })
                .await;
                return express::error(ctx, 500, reason);
            }
            return express::json(
                ctx,
                200,
                &json!({ "ok": true, "hasToken": !token.is_empty() }),
                &[],
            );
        }
        Route::SettingsTaskAttribution => {
            if !local {
                return express::json(
                    ctx,
                    403,
                    &json!({
                        "error": "任务归因模式仅可在本机 (localhost) 修改",
                        "code": "local_only",
                    }),
                    &[],
                );
            }
            let raw = request_body.get("mode").and_then(|v| match v {
                Value::String(s) => Some(s.clone()),
                Value::Null => None,
                other => Some(multicc_core::js::serde::js_string(other)),
            });
            let root = app.data_root.clone();
            let outcome = tokio::task::spawn_blocking(move || {
                super::task_routes::write_attribution_mode(&root, raw.as_deref())
            })
            .await;
            return match outcome {
                Ok(Ok(mode)) => express::json(ctx, 200, &json!({ "ok": true, "mode": mode }), &[]),
                Ok(Err((status, body))) => express::json(ctx, status, &body, &[]),
                Err(_) => express::error(ctx, 500, "task attribution persistence failed"),
            };
        }
        Route::UpdateStatus => return super::update_status::read(app, ctx).await,
        Route::Update => {
            return super::update_start::start(
                app,
                ctx,
                &request_body,
                snapshot.shutting_down || app.host_lifecycle.pending(),
            )
            .await;
        }
        Route::OpsEnv => {
            return express::json(ctx, 200, &ops::environment(&app.home_dir).await, &[]);
        }
        Route::OpsRunStart => {
            let (status, result) = app.ops_terminal.start(&request_body, &app.home_dir);
            return express::json(ctx, status, &result, &[]);
        }
        Route::OpsRunStatus => {
            let from = query_string(&query_value(&ctx.original_url, "from"));
            let from = offset(multicc_core::js::serde::js_string_to_number(&from));
            return express::json(ctx, 200, &app.ops_terminal.status(from), &[]);
        }
        Route::OpsRunStop => {
            let from = offset(multicc_core::js::serde::js_to_number(&request_body["from"]));
            return express::json(ctx, 200, &app.ops_terminal.stop(from), &[]);
        }
        _ => {}
    }
    if let Some(response) =
        super::host_lifecycle::handle(app, route, ctx, &request_body, snapshot.shutting_down).await
    {
        return response;
    }
    if let Some(response) = super::host_power::handle(app, route, ctx, &request_body, local).await {
        return response;
    }
    if let Some(response) = super::host_system::handle(app, route, ctx, &request_body, local).await
    {
        return response;
    }
    if let Some(response) = developer_tools::handle(app, ctx, route, &app.ops_terminal).await {
        return response;
    }
    if let Some(response) = agent_install::handle(app, ctx, route, local, &app.ops_terminal).await {
        return response;
    }
    let mut payload = Map::new();
    for (name, index) in route.params() {
        let raw = parts.get(*index).copied().unwrap_or("");
        match decoded(ctx, raw) {
            Ok(value) => {
                payload.insert((*name).to_string(), Value::String(value));
            }
            Err(response) => return response,
        }
    }
    if let Some(input) = doctor_input(&route, &payload, &request_body) {
        let result = if matches!(route, Route::EnvDoctorStart | Route::SessionDoctorStart) {
            app.host_doctors.start(app, route, input).await
        } else {
            app.host_doctors.result(route, &input)
        };
        return doctor_response(ctx, &route, json!({"result":result}));
    }
    express::error(ctx, 500, "unhandled host ops route")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claim_delegates_to_the_kernel() {
        assert_eq!(claim(&Method::POST, "/api/restart"), Some(Route::Restart));
        assert_eq!(
            claim(&Method::POST, "/api/settings/power/unlock-password"),
            Some(Route::SettingsPowerUnlockPasswordSet)
        );
        assert_eq!(
            claim(&Method::DELETE, "/api/settings/power/unlock-password"),
            Some(Route::SettingsPowerUnlockPasswordClear)
        );
        assert_eq!(
            claim(&Method::POST, "/api/tunnel/restart/natapp"),
            Some(Route::TunnelRestart)
        );
        assert_eq!(
            claim(&Method::GET, "/api/sessions/s1/doctor"),
            Some(Route::SessionDoctorList)
        );
        assert_eq!(claim(&Method::GET, "/api/restart"), None);
        assert_eq!(
            claim(&Method::POST, "/api/settings/power"),
            Some(Route::SettingsPower)
        );
    }

    #[test]
    fn options_share_is_this_clusters_method_list() {
        assert_eq!(
            options_share("/api/system/ops-run").as_deref(),
            Some("GET,HEAD,POST")
        );
        assert_eq!(
            options_share("/api/settings/power/unlock-password").as_deref(),
            Some("POST,DELETE")
        );
        assert_eq!(
            options_share("/api/settings/power").as_deref(),
            Some("POST")
        );
        assert_eq!(
            options_share("/api/sessions/s1/doctor").as_deref(),
            Some("POST,GET,HEAD")
        );
        assert_eq!(options_share("/api/not-a-route"), None);
    }
}

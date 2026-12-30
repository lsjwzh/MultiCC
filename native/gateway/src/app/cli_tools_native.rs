//! Pure-Rust CLI tools version detection, installation, upgrade and unpin routes.
//!
//! Serves the 6 `/api/cli/*` endpoints in standalone (`--no-node`) mode on top of
//! [`multicc_core::cli_tools_runtime::Runtime`], [`multicc_core::cli_capability`],
//! [`multicc_core::cli_upstream_version`] and [`multicc_core::homebrew_takeover`]:
//!
//! * `GET|HEAD /api/cli/versions` (cached 24h, `?refresh=1` / `?force=1` forces re-probe)
//! * `GET|HEAD /api/cli/install-specs`
//! * `POST     /api/cli/:cli/install`
//! * `POST     /api/cli/:cli/upgrade` (supports optional `{ "version": "..." }`)
//! * `POST     /api/cli/:cli/unpin`
//! * `GET|HEAD /api/cli/install-status/:jobId`

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Response};
use chrono::{SecondsFormat, Utc};
use futures_util::future::join_all;
use multicc_core::claude_lane;
use multicc_core::cli_capability;
use multicc_core::cli_switch::SUPPORTED_CHAT_CLIS;
use multicc_core::cli_tools_runtime::{official_specs, Runtime};
use multicc_core::cli_upstream_version;
use multicc_core::desktop_release;
use multicc_core::dotenv;
use multicc_core::homebrew_takeover;
use multicc_core::http_gate::{query_param, QueryParam};
use multicc_core::js::{self, js_trim, JsString, JsValue};
use multicc_core::outbound_proxy;
use multicc_core::pypi_release;
use serde_json::{json, Map, Value};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use super::download::decode_uri_component;
use super::express::{self, RequestCtx};
use super::App;
use crate::cli_bin;

#[cfg(target_os = "macos")]
mod claude_native_recovery;

const VERSION_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const UPSTREAM_FETCH_TIMEOUT: Duration = Duration::from_millis(8000);
const UPSTREAM_MAX_BODY: usize = 256 * 1024;
/// The simple index lists every file of every release (~3 KB per release today).
const PYPI_MAX_BODY: usize = 4 * 1024 * 1024;
const DEFAULT_JOB_TIMEOUT_MS: u64 = 900_000;

/// Claimed `/api/cli/*` route variants (`Copy` so they embed directly in `app::Route`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    VersionsGet,
    InstallSpecsGet,
    InstallPost,
    UpgradePost,
    UnpinPost,
    InstallStatusGet,
    Options(&'static str),
}

/// Process-local state for CLI version caching and active install/upgrade jobs.
#[derive(Default, Clone)]
pub struct CliToolsState {
    runtime: Arc<OnceLock<Mutex<Runtime>>>,
}

impl CliToolsState {
    pub fn new() -> Self {
        Self::default()
    }

    fn runtime(&self) -> &Mutex<Runtime> {
        self.runtime.get_or_init(|| Mutex::new(build_runtime()))
    }

    fn request(&self, op: &str, input: &Value) -> Value {
        let mut guard = self
            .runtime()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        js::to_serde(&guard.request(op, &js::from_serde(input)))
    }

    fn push_log(&self, job_id: &str, chunk: &str) {
        if chunk.is_empty() {
            return;
        }
        let mut guard = self
            .runtime()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let payload = JsValue::object(vec![
            ("id", JsValue::String(JsString::from_rust_str(job_id))),
            ("text", JsValue::String(JsString::from_rust_str(chunk))),
        ]);
        let _ = guard.request("jobLog", &payload);
    }
}

fn shared_state() -> &'static CliToolsState {
    static STATE: OnceLock<CliToolsState> = OnceLock::new();
    STATE.get_or_init(CliToolsState::new)
}

/// Match `/api/cli/*` routes with Express's case-insensitive literals and
/// optional single trailing slash.
pub fn claim(method: &Method, path: &str) -> Option<Route> {
    let rest = path.strip_prefix("/api/")?;
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    if rest.is_empty() {
        return None;
    }
    let parts: Vec<&str> = rest.split('/').collect();
    if parts.iter().any(|segment| segment.is_empty()) {
        return None;
    }
    if !parts[0].eq_ignore_ascii_case("cli") {
        return None;
    }
    match parts.as_slice() {
        [_, second] if second.eq_ignore_ascii_case("versions") => match method.as_str() {
            "GET" | "HEAD" => Some(Route::VersionsGet),
            "OPTIONS" => Some(Route::Options("GET,HEAD")),
            _ => None,
        },
        [_, second] if second.eq_ignore_ascii_case("install-specs") => match method.as_str() {
            "GET" | "HEAD" => Some(Route::InstallSpecsGet),
            "OPTIONS" => Some(Route::Options("GET,HEAD")),
            _ => None,
        },
        [_, second, _job_id] if second.eq_ignore_ascii_case("install-status") => {
            match method.as_str() {
                "GET" | "HEAD" => Some(Route::InstallStatusGet),
                "OPTIONS" => Some(Route::Options("GET,HEAD")),
                _ => None,
            }
        }
        [_, _cli, action] if action.eq_ignore_ascii_case("install") => match method.as_str() {
            "POST" => Some(Route::InstallPost),
            "OPTIONS" => Some(Route::Options("POST")),
            _ => None,
        },
        [_, _cli, action] if action.eq_ignore_ascii_case("upgrade") => match method.as_str() {
            "POST" => Some(Route::UpgradePost),
            "OPTIONS" => Some(Route::Options("POST")),
            _ => None,
        },
        [_, _cli, action] if action.eq_ignore_ascii_case("unpin") => match method.as_str() {
            "POST" => Some(Route::UnpinPost),
            "OPTIONS" => Some(Route::Options("POST")),
            _ => None,
        },
        _ => None,
    }
}

/// Handle a claimed `/api/cli/*` route using the module's shared [`CliToolsState`].
pub async fn handle(
    app: &Arc<App>,
    route: Route,
    ctx: &RequestCtx,
    body: &Value,
) -> Response<Body> {
    handle_with_state(app, shared_state(), route, ctx, body).await
}

/// Handle a claimed `/api/cli/*` route using an explicit [`CliToolsState`]
/// (for callers that mount [`CliToolsState`] directly on [`App`]).
pub async fn handle_with_state(
    app: &Arc<App>,
    state: &CliToolsState,
    route: Route,
    ctx: &RequestCtx,
    body: &Value,
) -> Response<Body> {
    match route {
        Route::Options(allow) => express::send(
            ctx,
            200,
            "text/html; charset=utf-8",
            allow.as_bytes().to_vec(),
            &[("Allow", allow)],
        ),
        Route::InstallSpecsGet => {
            let availability = tokio::task::spawn_blocking(cli_availability_summary)
                .await
                .unwrap_or_else(|_| json!({}));
            let reply = state.request("specs", &json!({ "availability": availability }));
            send_runtime_response(ctx, &reply)
        }
        Route::VersionsGet => {
            let force = matches!(
                query_param(&ctx.original_url, "refresh"),
                QueryParam::Text(ref v) if v == "1"
            ) || matches!(
                query_param(&ctx.original_url, "force"),
                QueryParam::Text(ref v) if v == "1"
            );
            let reply = collect_versions(app, state, force).await;
            send_runtime_response(ctx, &reply)
        }
        Route::InstallStatusGet => {
            let Some(raw_id) = path_segment(&ctx.path, 2) else {
                return express::json(
                    ctx,
                    404,
                    &json!({ "ok": false, "error": "job not found" }),
                    &[],
                );
            };
            let Some(job_id) = decode_uri_component(raw_id) else {
                return express::error(ctx, 400, "Failed to decode param");
            };
            let lookup = state.request("jobStatus", &json!({ "id": job_id, "lookupOnly": true }));
            if lookup.get("response").is_some_and(|v| !v.is_null()) {
                return send_runtime_response(ctx, &lookup);
            }
            let availability = tokio::task::spawn_blocking(cli_availability_summary)
                .await
                .unwrap_or_else(|_| json!({}));
            let reply = state.request(
                "jobStatus",
                &json!({ "id": job_id, "availability": availability }),
            );
            send_runtime_response(ctx, &reply)
        }
        Route::InstallPost => handle_install_or_upgrade(app, state, ctx, body, false).await,
        Route::UpgradePost => handle_install_or_upgrade(app, state, ctx, body, true).await,
        Route::UnpinPost => handle_unpin(app, state, ctx).await,
    }
}

/// Optionally start the background periodic version refresh (15s after startup,
/// then every 24 hours), mirroring `cliTools.startUpdateWatch()`.
#[allow(dead_code)]
pub fn start_update_watch(app: Arc<App>, state: CliToolsState) {
    let plan = state.request("watchStart", &json!({}));
    if plan["start"] != true {
        return;
    }
    let startup_ms = plan["startupMs"].as_u64().unwrap_or(15_000);
    let interval_ms = plan["intervalMs"].as_u64().unwrap_or(86_400_000);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(startup_ms)).await;
        let _ = collect_versions(&app, &state, true).await;
        let mut ticker = tokio::time::interval(Duration::from_millis(interval_ms));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ticker.tick().await;
        loop {
            ticker.tick().await;
            let _ = collect_versions(&app, &state, true).await;
        }
    });
}

// ── Runtime construction ────────────────────────────────────────────────────

fn build_runtime() -> Runtime {
    let catalog_raw = cli_capability::catalog().unwrap_or_else(|_| "{}".to_owned());
    let catalog_doc: Value = serde_json::from_str(&catalog_raw).unwrap_or_else(|_| json!({}));
    let specs = official_specs(&catalog_doc["updates"]);
    let npm_packages = catalog_doc["npmPackages"].clone();
    let pypi_packages = catalog_doc["pypiPackages"].clone();
    let desktop_packages = catalog_doc["desktopPackages"].clone();

    let mut catalog = Vec::with_capacity(SUPPORTED_CHAT_CLIS.len());
    for id in SUPPORTED_CHAT_CLIS {
        let canonical = cli_capability::name_of(id);
        let family = cli_capability::family_of(id);
        let family_id = family.map(|f| f.id).unwrap_or(canonical.as_str());
        let family_name = family.map(|f| f.name).unwrap_or(canonical.as_str());
        let bundled = catalog_doc["bundled"][&canonical] == true;
        let terminal = catalog_doc["lanes"][family_id]["terminal"]
            .as_array()
            .is_some_and(|rows| {
                rows.iter()
                    .any(|row| row["lane"] == canonical.as_str() && row["offered"] == true)
            });
        let engines = catalog_doc["bundledEngines"]
            .get(family_id)
            .cloned()
            .filter(Value::is_array)
            .unwrap_or_else(|| json!([]));
        catalog.push(json!({
            "id": id,
            "canonical": canonical,
            "family": family_id,
            "familyName": family_name,
            "bundled": bundled,
            "terminal": terminal,
            "engines": engines,
        }));
    }

    Runtime::new(json!({
        "specs": specs,
        "supported": SUPPORTED_CHAT_CLIS,
        "npmPackages": npm_packages,
        "pypiPackages": pypi_packages,
        "desktopPackages": desktop_packages,
        "catalog": catalog,
    }))
}

// ── Helpers ─────────────────────────────────────────────────────────────────

fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as f64)
        .unwrap_or(0.0)
}

fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn path_segment(path: &str, index: usize) -> Option<&str> {
    let rest = path.strip_prefix("/api/")?;
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    rest.split('/').nth(index).filter(|s| !s.is_empty())
}

fn send_runtime_response(ctx: &RequestCtx, reply: &Value) -> Response<Body> {
    let response = &reply["response"];
    let status = response["status"]
        .as_u64()
        .and_then(|code| u16::try_from(code).ok())
        .unwrap_or(500);
    let body = &response["body"];
    express::json(ctx, status, body, &[])
}

fn resolve_cli_commands_and_availability() -> (Value, Value) {
    let mut commands = Map::new();
    let mut availability = Map::new();
    for id in SUPPORTED_CHAT_CLIS {
        match cli_bin::resolve_cli_bin(id) {
            Ok(resolved) => {
                let runnable = cli_bin::is_resolved_runnable(&resolved);
                let text = resolved.to_string_lossy().into_owned();
                commands.insert(id.to_owned(), Value::String(text));
                availability.insert(id.to_owned(), json!({ "available": runnable }));
            }
            Err(_) => {
                commands.insert(id.to_owned(), Value::Null);
                availability.insert(id.to_owned(), json!({ "available": false }));
            }
        }
    }
    (Value::Object(commands), Value::Object(availability))
}

fn cli_availability_summary() -> Value {
    resolve_cli_commands_and_availability().1
}

fn read_pins(state: &CliToolsState) -> (Value, Value) {
    let pin_names = state.request("pinNames", &json!({}));
    let mut pins = Map::new();
    let mut real_paths = Map::new();
    for name in pin_names.as_array().into_iter().flatten() {
        let Some(env_name) = name.as_str() else {
            continue;
        };
        if let Ok(raw) = std::env::var(env_name) {
            let trimmed = js_trim(&raw).to_owned();
            if !trimmed.is_empty() {
                let real = std::fs::canonicalize(&trimmed)
                    .unwrap_or_else(|_| PathBuf::from(&trimmed))
                    .to_string_lossy()
                    .into_owned();
                real_paths.insert(trimmed.clone(), Value::String(real));
            }
            pins.insert(env_name.to_owned(), Value::String(raw));
        }
    }
    (Value::Object(pins), Value::Object(real_paths))
}

async fn active_cli_lanes(app: &App) -> Value {
    let active_ids = app.native_chat.active_session_ids().await;
    if active_ids.is_empty() {
        return json!([]);
    }
    let Ok(records) = app.session_records() else {
        return json!([]);
    };
    let active = tokio::task::spawn_blocking(move || {
        records
            .read(|tables| {
                let mut lanes = Vec::new();
                for id in &active_ids {
                    if let Some(record) = tables.sessions.get(&JsString::from(id.as_str())) {
                        if let Some(JsValue::String(cli)) = record.get("cli") {
                            let text = cli.to_string_lossy();
                            if !text.is_empty() {
                                lanes.push(Value::String(text));
                            }
                        }
                    }
                }
                lanes
            })
            .unwrap_or_default()
    })
    .await
    .unwrap_or_default();
    Value::Array(active)
}

async fn probe_local_version(state: &CliToolsState, cmd: String) -> Value {
    let mut command = Command::new(&cmd);
    command.arg("--version");
    command.stdin(Stdio::null());
    command.stdout(Stdio::piped());
    command.stderr(Stdio::piped());
    command.kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW

    let raw = match tokio::time::timeout(VERSION_PROBE_TIMEOUT, command.output()).await {
        Ok(Ok(output)) => {
            let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
            let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
            let error = if output.status.success() {
                Value::Null
            } else {
                Value::String(format!("exit status {}", output.status))
            };
            json!({ "stdout": stdout, "stderr": stderr, "error": error })
        }
        Ok(Err(err)) => json!({ "stdout": "", "stderr": "", "error": err.to_string() }),
        Err(_) => json!({ "stdout": "", "stderr": "", "error": "timeout" }),
    };
    state.request("probeVersion", &raw)
}

fn registry_candidates(home_dir: &Path) -> Vec<String> {
    let mut env = Map::new();
    for key in [
        "npm_config_registry",
        "NPM_CONFIG_REGISTRY",
        "NPM_CONFIG_USERCONFIG",
        "npm_config_userconfig",
        "MULTICC_CLI_REGISTRY_FALLBACKS",
    ] {
        if let Ok(value) = std::env::var(key) {
            env.insert(key.to_owned(), Value::String(value));
        }
    }
    let default_npmrc = home_dir.join(".npmrc").to_string_lossy().into_owned();
    let input = json!({
        "env": env,
        "options": {},
        "defaultNpmrcPath": default_npmrc,
    });
    let result =
        cli_upstream_version::request("resolveRegistryCandidates", &js::from_serde(&input));
    js::to_serde(&result)
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect()
}

async fn fetch_latest_version(app: &App, pkg: &str) -> Value {
    let home = app.home_dir.clone();
    let candidates = tokio::task::spawn_blocking(move || registry_candidates(&home))
        .await
        .unwrap_or_default();
    for base in candidates {
        let url_str =
            cli_upstream_version::latest_url(&JsValue::string(pkg), &JsValue::string(&base))
                .to_string_lossy();
        let Ok(url) = reqwest::Url::parse(&url_str) else {
            continue;
        };
        let request = crate::outbound::Request {
            method: reqwest::Method::GET,
            url,
            headers: vec![
                ("User-Agent".into(), "multicc-cli-version-check/1.0".into()),
                ("Accept".into(), "application/json".into()),
            ],
            body: None,
            timeout: UPSTREAM_FETCH_TIMEOUT,
            follow_redirects: true,
            max_body: Some(UPSTREAM_MAX_BODY),
        };
        let Ok(reply) = app.outbound.send(request).await else {
            continue;
        };
        if reply.status != 200 {
            continue;
        }
        let Ok(doc) = serde_json::from_slice::<Value>(&reply.body) else {
            continue;
        };
        let Some(raw_ver) = doc.get("version").and_then(Value::as_str) else {
            continue;
        };
        let trimmed = js_trim(raw_ver);
        let cleaned = trimmed.strip_prefix('v').unwrap_or(trimmed);
        if cli_upstream_version::parse_semver(&JsValue::string(cleaned)).is_some() {
            return json!({ "version": cleaned, "registry": base });
        }
    }
    json!({ "version": null, "registry": null })
}

/// Newest release of a generic PyPI-backed CLI. dsh uses the official Desktop
/// feed below instead, so there is no registry for its install environment.
async fn fetch_pypi_latest(app: &App, project: &str) -> Value {
    let Ok(url) = reqwest::Url::parse(&pypi_release::index_url(project)) else {
        return json!({ "version": null, "registry": null });
    };
    let request = crate::outbound::Request {
        method: reqwest::Method::GET,
        url,
        headers: vec![
            ("User-Agent".into(), "multicc-cli-version-check/1.0".into()),
            ("Accept".into(), pypi_release::SIMPLE_JSON.into()),
        ],
        body: None,
        timeout: UPSTREAM_FETCH_TIMEOUT,
        follow_redirects: true,
        max_body: Some(PYPI_MAX_BODY),
    };
    let version = match app.outbound.send(request).await {
        Ok(reply) if reply.status == 200 => serde_json::from_slice::<Value>(&reply.body)
            .ok()
            .and_then(|index| {
                pypi_release::latest(
                    &index,
                    project,
                    std::env::consts::OS,
                    std::env::consts::ARCH,
                )
            }),
        _ => None,
    };
    json!({ "version": version, "registry": null })
}

async fn fetch_desktop_latest(app: &App) -> Value {
    let Some(feed) = desktop_release::feed_url(std::env::consts::OS, std::env::consts::ARCH) else {
        return json!({ "version": null, "registry": null });
    };
    let Ok(url) = reqwest::Url::parse(feed) else {
        return json!({ "version": null, "registry": null });
    };
    let request = crate::outbound::Request {
        method: reqwest::Method::GET,
        url,
        headers: vec![("User-Agent".into(), "multicc-cli-version-check/1.0".into())],
        body: None,
        timeout: UPSTREAM_FETCH_TIMEOUT,
        follow_redirects: true,
        max_body: Some(64 * 1024),
    };
    let version = match app.outbound.send(request).await {
        Ok(reply) if reply.status == 200 => desktop_release::latest(&reply.body),
        _ => None,
    };
    json!({ "version": version, "registry": null })
}

async fn collect_versions(app: &App, state: &CliToolsState, force: bool) -> Value {
    let now = now_ms();
    let local = {
        let peek = state.request("localPeek", &json!({ "now": now, "force": force }));
        if js::serde::truthy(&peek) {
            peek
        } else {
            let (commands, availability) =
                tokio::task::spawn_blocking(resolve_cli_commands_and_availability)
                    .await
                    .unwrap_or_else(|_| (json!({}), json!({})));
            let plan = state.request(
                "localPlan",
                &json!({
                    "now": now,
                    "force": force,
                    "commands": commands,
                    "availability": availability,
                    "bundledVersions": {},
                }),
            );
            if plan["cached"] == true {
                plan
            } else {
                let probes = plan["probes"].as_array().cloned().unwrap_or_default();
                let futures = probes.into_iter().map(|mut item| async move {
                    let cmd = item["cmd"].as_str().unwrap_or_default().to_owned();
                    let result = probe_local_version(state, cmd).await;
                    item["result"] = result;
                    item
                });
                let results = join_all(futures).await;
                state.request(
                    "localCommit",
                    &json!({
                        "now": plan["at"],
                        "initial": plan["initial"],
                        "results": results,
                    }),
                )
            }
        }
    };

    // Pure-Rust Claude lane reproduces `@anthropic-ai/claude-agent-sdk` wire
    // protocol (`SDK_VERSION`) verified against `SUPPORTED_CLI_VERSION`. Keep
    // the local `claude` CLI aligned to this baseline instead of racing ahead
    // to unverified npm releases.
    let baseline = Value::String(claude_lane::SUPPORTED_CLI_VERSION.to_owned());
    let protocol_compat = claude_protocol_compat();
    let upstream = {
        let plan = state.request(
            "latestPlan",
            &json!({
                "now": now_ms(),
                "force": force,
                "versions": local["versions"],
                "baseline": baseline,
            }),
        );
        if plan["cached"] == true {
            plan
        } else {
            let probes = plan["probes"].as_array().cloned().unwrap_or_default();
            let futures = probes.into_iter().map(|item| async move {
                let family = item["family"].clone();
                let pkg = item["pkg"].as_str().unwrap_or_default().to_owned();
                let result = if item["source"] == "desktop" {
                    fetch_desktop_latest(app).await
                } else if item["source"] == "pypi" {
                    fetch_pypi_latest(app, &pkg).await
                } else {
                    fetch_latest_version(app, &pkg).await
                };
                json!({ "family": family, "result": result })
            });
            let results = join_all(futures).await;
            state.request(
                "latestCommit",
                &json!({
                    "now": plan["at"],
                    "initial": plan["initial"],
                    "registry": plan["registry"],
                    "results": results,
                }),
            )
        }
    };

    let active = active_cli_lanes(app).await;
    let state_clone = state.clone();
    let (pins, real_paths) = tokio::task::spawn_blocking(move || read_pins(&state_clone))
        .await
        .unwrap_or_else(|_| (json!({}), json!({})));
    let sep = std::path::MAIN_SEPARATOR.to_string();

    state.request(
        "versions",
        &json!({
            "local": local,
            "upstream": upstream,
            "baseline": baseline,
            "protocolCompat": protocol_compat,
            "active": active,
            "pins": pins,
            "realPaths": real_paths,
            "sep": sep,
        }),
    )
}

fn claude_protocol_compat() -> Value {
    json!({
        "claude": {
            "engine": "Claude Agent SDK",
            "sdkVersion": claude_lane::SDK_VERSION,
            "cliVersion": claude_lane::SUPPORTED_CLI_VERSION,
            "minCliVersion": claude_lane::MIN_SUPPORTED_CLI_VERSION,
        }
    })
}

// ── Install & upgrade ───────────────────────────────────────────────────────

fn validate_requested_version(body: &Value) -> Result<Option<String>, &'static str> {
    let Some(raw) = body.get("version").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let Some(text) = raw.as_str() else {
        return Err("version must be a string");
    };
    let trimmed = js_trim(text);
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > 64
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+' | b'_'))
    {
        return Err("invalid version");
    }
    Ok(Some(trimmed.to_owned()))
}

fn apply_npm_version(command: &str, version: Option<&str>) -> String {
    let Some(version) = version.filter(|v| !v.is_empty()) else {
        return command.to_owned();
    };
    let mut tokens: Vec<String> = command.split_whitespace().map(str::to_owned).collect();
    // Locate `npm install -g <pkg>` (including after `brew uninstall ... &&`).
    let Some(idx) = tokens
        .windows(3)
        .position(|w| w[0] == "npm" && w[1] == "install" && w[2] == "-g")
    else {
        return command.to_owned();
    };
    let pkg_idx = idx + 3;
    let Some(pkg) = tokens.get(pkg_idx) else {
        return command.to_owned();
    };
    let base_pkg = if let Some(rest) = pkg.strip_prefix('@') {
        match rest.split_once('/') {
            Some((scope, name_ver)) => {
                let name = name_ver.split('@').next().unwrap_or(name_ver);
                format!("@{scope}/{name}")
            }
            None => pkg.clone(),
        }
    } else {
        pkg.split('@').next().unwrap_or(pkg).to_owned()
    };
    tokens[pkg_idx] = format!("{base_pkg}@{version}");
    tokens.join(" ")
}

fn resolve_homebrew_owner(cmd: &str, env_path: &str) -> Value {
    if cmd.is_empty() {
        return Value::Null;
    }
    let candidate = Path::new(cmd);
    let resolved = if candidate.components().count() > 1 {
        candidate.exists().then(|| candidate.to_path_buf())
    } else {
        std::env::split_paths(env_path)
            .map(|dir| dir.join(cmd))
            .find(|p| p.exists())
    };
    let Some(resolved_path) = resolved else {
        return Value::Null;
    };
    let real = std::fs::canonicalize(&resolved_path).unwrap_or_else(|_| resolved_path.clone());
    let basename = resolved_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let input = json!({
        "real": real.to_string_lossy(),
        "basename": basename,
        "resolved": resolved_path.to_string_lossy(),
    });
    js::to_serde(&homebrew_takeover::request(
        "owner",
        &js::from_serde(&input),
    ))
}

fn random_job_id() -> String {
    let mut bytes = [0u8; 8];
    let _ = getrandom::fill(&mut bytes);
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("cli-install_{hex}")
}

fn apply_env_patch(env: &mut HashMap<String, String>, patch: &Value, case_insensitive: bool) {
    if let Some(map) = patch.as_object() {
        for (key, value) in map {
            if let Some(text) = value.as_str() {
                if case_insensitive {
                    if let Some(existing_key) = env
                        .keys()
                        .find(|existing| existing.eq_ignore_ascii_case(key))
                        .cloned()
                    {
                        env.insert(existing_key, text.to_owned());
                        continue;
                    }
                }
                env.insert(key.clone(), text.to_owned());
            }
        }
    }
}

async fn build_child_env(app: &App, patch: &Value) -> HashMap<String, String> {
    let mut env: HashMap<String, String> = std::env::vars().collect();
    apply_env_patch(&mut env, patch, cfg!(windows));
    if !outbound_proxy::has_proxy_env(&env) {
        if let Ok(probe_url) = reqwest::Url::parse("https://registry.npmjs.org/") {
            if let Ok(proxy) = app.outbound.proxy_for_url(&probe_url).await {
                if !proxy.is_empty() {
                    env.insert("HTTP_PROXY".into(), proxy.clone());
                    env.insert("HTTPS_PROXY".into(), proxy.clone());
                    env.insert("http_proxy".into(), proxy.clone());
                    env.insert("https_proxy".into(), proxy);
                }
            }
        }
    }
    outbound_proxy::ensure_loopback_no_proxy_env(&env)
}

async fn handle_install_or_upgrade(
    app: &Arc<App>,
    state: &CliToolsState,
    ctx: &RequestCtx,
    body: &Value,
    upgrade: bool,
) -> Response<Body> {
    let Some(raw_cli) = path_segment(&ctx.path, 1) else {
        return express::json(
            ctx,
            400,
            &json!({ "ok": false, "error": "unsupported cli" }),
            &[],
        );
    };
    let Some(requested) = decode_uri_component(raw_cli) else {
        return express::error(ctx, 400, "Failed to decode param");
    };
    let requested_version = match validate_requested_version(body) {
        Ok(v) => v,
        Err(message) => {
            return express::json(ctx, 400, &json!({ "ok": false, "error": message }), &[]);
        }
    };

    let kind = if upgrade { "upgrade" } else { "install" };
    let validation = state.request(
        "installValidate",
        &json!({ "kind": kind, "requested": requested }),
    );
    if validation.get("response").is_some_and(|v| !v.is_null()) {
        return send_runtime_response(ctx, &validation);
    }

    let availability = if validation["needAvailability"] == true {
        tokio::task::spawn_blocking(cli_availability_summary)
            .await
            .unwrap_or_else(|_| json!({}))
    } else {
        Value::Null
    };
    let plan = state.request(
        "installPlan",
        &json!({
            "kind": kind,
            "requested": requested,
            "availability": availability,
        }),
    );
    if plan.get("response").is_some_and(|v| !v.is_null()) {
        return send_runtime_response(ctx, &plan);
    }

    let cli = plan["cli"].as_str().unwrap_or_default().to_owned();
    let current_path = std::env::var("PATH").unwrap_or_default();
    let local_bin = app
        .home_dir
        .join(".local/bin")
        .to_string_lossy()
        .into_owned();
    let sep = std::path::MAIN_SEPARATOR.to_string();
    let environment = state.request(
        "installEnvironment",
        &json!({
            "cli": cli,
            "path": current_path,
            "localBin": local_bin,
            "sep": sep,
        }),
    );
    let target = environment["target"].as_str().unwrap_or(&cli).to_owned();
    let env_path = environment["patch"]["PATH"]
        .as_str()
        .unwrap_or(&current_path)
        .to_owned();

    let (cmd_str, real_str) = {
        let cli_for_probe = cli.clone();
        tokio::task::spawn_blocking(move || {
            let cmd = cli_bin::resolve_cli_bin(&cli_for_probe)
                .map(|v| v.to_string_lossy().into_owned())
                .unwrap_or_default();
            let real = if cmd.is_empty() {
                String::new()
            } else {
                std::fs::canonicalize(&cmd)
                    .unwrap_or_else(|_| PathBuf::from(&cmd))
                    .to_string_lossy()
                    .into_owned()
            };
            (cmd, real)
        })
        .await
        .unwrap_or_default()
    };

    let effective_version = requested_version
        .as_deref()
        .or_else(|| (target == "claude").then_some(claude_lane::SUPPORTED_CLI_VERSION));

    let native = state.request(
        "nativeUpgrade",
        &json!({
            "cmd": cmd_str,
            "real": real_str,
            "target": target,
            "sep": sep,
            "version": effective_version,
        }),
    );
    let spec_command = plan["command"].as_str().unwrap_or_default().to_owned();
    let needs_brew = state.request(
        "needsBrewProbe",
        &json!({
            "nativeUpgrade": native,
            "command": spec_command,
        }),
    );
    let brew_owner = if needs_brew == true {
        let cmd_clone = cmd_str.clone();
        let path_clone = env_path.clone();
        tokio::task::spawn_blocking(move || resolve_homebrew_owner(&cmd_clone, &path_clone))
            .await
            .unwrap_or(Value::Null)
    } else {
        Value::Null
    };

    let job_id = random_job_id();
    let launched = state.request(
        "launch",
        &json!({
            "cli": cli,
            "id": job_id,
            "at": now_iso(),
            "nativeUpgrade": native,
            "brewOwner": brew_owner,
            "expectedVersion": effective_version,
        }),
    );
    let base_command = launched["command"].as_str().unwrap_or_default().to_owned();
    let exec_command = apply_npm_version(&base_command, effective_version);
    let timeout_ms = launched["timeoutMs"]
        .as_u64()
        .unwrap_or(DEFAULT_JOB_TIMEOUT_MS);

    let mut child_env = build_child_env(app, &environment["patch"]).await;
    if target == "dsh" {
        // The fixed Desktop URL always selects the current stable bundle.
        // An explicit version is intentionally ignored because DeepSeek does
        // not publish versioned standalone CLI archives.
        child_env.remove("DSH_RUNTIME_VERSION");
    }
    spawn_install_job(
        state.clone(),
        job_id.clone(),
        exec_command.clone(),
        child_env,
        timeout_ms,
        #[cfg(target_os = "macos")]
        (target == "claude" && native.is_string())
            .then(|| {
                claude_native_recovery::Recovery::new(
                    app.clone(),
                    &cmd_str,
                    &real_str,
                    effective_version?,
                )
            })
            .flatten(),
    );

    let active = if plan["needActive"] == true {
        active_cli_lanes(app).await
    } else {
        json!([])
    };
    let mut reply = state.request(
        "installResponse",
        &json!({
            "id": job_id,
            "kind": kind,
            "active": active,
        }),
    );
    if let Some(body_obj) = reply
        .get_mut("response")
        .and_then(|r| r.get_mut("body"))
        .and_then(Value::as_object_mut)
    {
        if exec_command != base_command {
            body_obj.insert("command".to_owned(), Value::String(exec_command));
        }
        body_obj
            .entry("status".to_owned())
            .or_insert_with(|| Value::String("running".into()));
    }
    send_runtime_response(ctx, &reply)
}

fn spawn_install_job(
    state: CliToolsState,
    job_id: String,
    command_text: String,
    env: HashMap<String, String>,
    timeout_ms: u64,
    #[cfg(target_os = "macos")] recovery: Option<claude_native_recovery::Recovery>,
) {
    tokio::spawn(async move {
        let budget = Duration::from_millis(timeout_ms);
        #[cfg(target_os = "macos")]
        let deadline = tokio::time::Instant::now() + budget;
        #[cfg(windows)]
        let mut cmd = {
            use std::os::windows::process::CommandExt;
            let mut c = Command::new("cmd.exe");
            c.args(["/D", "/S", "/C"]);
            c.as_std_mut().raw_arg(format!("\"{command_text}\""));
            c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
            c
        };
        #[cfg(not(windows))]
        let mut cmd = {
            let mut c = Command::new("bash");
            c.args(["-c", &command_text]);
            c
        };
        cmd.env_clear();
        cmd.envs(&env);
        cmd.stdin(Stdio::null());
        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::piped());
        cmd.kill_on_drop(true);

        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(err) => {
                state.request(
                    "jobEvent",
                    &json!({
                        "id": job_id,
                        "kind": "spawnError",
                        "at": now_iso(),
                        "error": err.to_string(),
                    }),
                );
                return;
            }
        };

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let out_task = tokio::spawn(pump_log(state.clone(), job_id.clone(), stdout));
        let err_task = tokio::spawn(pump_log(state.clone(), job_id.clone(), stderr));

        let wait_result = tokio::time::timeout(budget, child.wait()).await;
        match wait_result {
            Err(_) => {
                let res = state.request(
                    "jobEvent",
                    &json!({
                        "id": job_id,
                        "kind": "timeout",
                        "at": now_iso(),
                    }),
                );
                if res["kill"] == true {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                }
                let _ = out_task.await;
                let _ = err_task.await;
            }
            Ok(Err(err)) => {
                let _ = out_task.await;
                let _ = err_task.await;
                state.request(
                    "jobEvent",
                    &json!({
                        "id": job_id,
                        "kind": "error",
                        "at": now_iso(),
                        "error": err.to_string(),
                    }),
                );
            }
            Ok(Ok(status)) => {
                let _ = out_task.await;
                let _ = err_task.await;
                let code = status.code().map(Value::from).unwrap_or(Value::Null);
                #[cfg(target_os = "macos")]
                let code = if let Some(recovery) =
                    recovery.filter(|_| status.code().is_some_and(|code| code != 0))
                {
                    let job = state.request("jobStatus", &json!({"id": job_id}));
                    let log = job["response"]["body"]["job"]["logTail"]
                        .as_str()
                        .unwrap_or_default();
                    if claude_native_recovery::is_download_failure(log) {
                        state.push_log(
                            &job_id,
                            "\n[MultiCC] Claude 安装器连接中断，开始从官方发布源分段下载。\n",
                        );
                        match tokio::time::timeout_at(deadline, recovery.install(&job_id)).await {
                            Ok(Ok(())) => {
                                state.push_log(&job_id, "[MultiCC] 校验通过，已安装目标版本。\n");
                                Value::from(0)
                            }
                            Ok(Err(err)) => {
                                state.push_log(
                                    &job_id,
                                    &format!("[MultiCC] 官方包恢复失败：{err}\n"),
                                );
                                code
                            }
                            Err(_) => {
                                state.push_log(&job_id, "[MultiCC] 官方包下载或校验超时。\n");
                                code
                            }
                        }
                    } else {
                        code
                    }
                } else {
                    code
                };
                #[cfg(unix)]
                let signal = {
                    use std::os::unix::process::ExitStatusExt;
                    status
                        .signal()
                        .map(|sig| Value::String(format!("SIG{sig}")))
                        .unwrap_or(Value::Null)
                };
                #[cfg(not(unix))]
                let signal = Value::Null;

                let event = state.request(
                    "jobEvent",
                    &json!({
                        "id": job_id,
                        "kind": "exit",
                        "at": now_iso(),
                        "code": code,
                        "signal": signal,
                    }),
                );
                if event["accepted"] == true && event["refresh"] == true {
                    let availability = tokio::task::spawn_blocking(cli_availability_summary)
                        .await
                        .unwrap_or_else(|_| json!({}));
                    let next = state.request(
                        "jobRefresh",
                        &json!({
                            "id": job_id,
                            "availability": availability,
                        }),
                    );
                    if next["verify"] == true {
                        let verify_cli = next["cli"].as_str().unwrap_or_default().to_owned();
                        if !verify_cli.is_empty() {
                            let cmd = tokio::task::spawn_blocking(move || {
                                cli_bin::resolve_cli_bin(&verify_cli)
                                    .map(|v| v.to_string_lossy().into_owned())
                                    .unwrap_or_default()
                            })
                            .await
                            .unwrap_or_default();
                            if !cmd.is_empty() {
                                let probed = probe_local_version(&state, cmd.clone()).await;
                                let state_for_pins = state.clone();
                                let (pins, _) =
                                    tokio::task::spawn_blocking(move || read_pins(&state_for_pins))
                                        .await
                                        .unwrap_or_else(|_| (json!({}), json!({})));
                                state.request(
                                    "jobVerify",
                                    &json!({
                                        "id": job_id,
                                        "cmd": cmd,
                                        "version": probed["version"],
                                        "pins": pins,
                                    }),
                                );
                            }
                        }
                    }
                }
            }
        }
    });
}

async fn pump_log<R>(state: CliToolsState, job_id: String, stream: Option<R>)
where
    R: tokio::io::AsyncRead + Unpin,
{
    let Some(mut reader) = stream else {
        return;
    };
    let mut buf = [0u8; 4096];
    loop {
        match reader.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let text = String::from_utf8_lossy(&buf[..n]);
                state.push_log(&job_id, &text);
            }
        }
    }
}

// ── Unpin ───────────────────────────────────────────────────────────────────

async fn handle_unpin(app: &App, state: &CliToolsState, ctx: &RequestCtx) -> Response<Body> {
    let Some(raw_cli) = path_segment(&ctx.path, 1) else {
        return express::json(
            ctx,
            400,
            &json!({ "ok": false, "error": "unsupported cli" }),
            &[],
        );
    };
    let Some(requested) = decode_uri_component(raw_cli) else {
        return express::error(ctx, 400, "Failed to decode param");
    };

    let validation = state.request("unpinValidate", &json!({ "requested": requested }));
    if validation.get("response").is_some_and(|v| !v.is_null()) {
        return send_runtime_response(ctx, &validation);
    }
    let env_name = validation["name"].as_str().unwrap_or_default().to_owned();
    let mut pin_map = Map::new();
    if let Ok(val) = std::env::var(&env_name) {
        pin_map.insert(env_name.clone(), Value::String(val));
    }
    let plan = state.request(
        "unpinStart",
        &json!({
            "requested": requested,
            "pins": Value::Object(pin_map),
        }),
    );
    if plan.get("response").is_some_and(|v| !v.is_null()) {
        return send_runtime_response(ctx, &plan);
    }

    let env_file = dotenv::config_path(&app.package_root);
    let content = tokio::fs::read_to_string(&env_file)
        .await
        .map(Value::String)
        .unwrap_or(Value::Null);
    let mut rewrite_input = plan.clone();
    rewrite_input["text"] = content;
    rewrite_input["at"] = Value::String(now_iso());
    let rewrite = state.request("unpinText", &rewrite_input);
    if rewrite.get("response").is_some_and(|v| !v.is_null()) {
        return send_runtime_response(ctx, &rewrite);
    }

    let next_text = rewrite["text"].as_str().unwrap_or_default().to_owned();
    let write_path = env_file.clone();
    let success = tokio::task::spawn_blocking(move || {
        let tmp_name = format!(
            "{}.tmp-{}",
            write_path.to_string_lossy(),
            std::process::id()
        );
        let tmp_path = PathBuf::from(&tmp_name);
        match std::fs::write(&tmp_path, next_text.as_bytes())
            .and_then(|_| std::fs::rename(&tmp_path, &write_path))
        {
            Ok(()) => true,
            Err(_) => {
                let _ = std::fs::remove_file(&tmp_path);
                false
            }
        }
    })
    .await
    .unwrap_or(false);

    if success {
        std::env::remove_var(&env_name);
    }
    let mut result_input = plan;
    result_input["success"] = Value::Bool(success);
    let reply = state.request("unpinResult", &result_input);
    send_runtime_response(ctx, &reply)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claim_matches_all_six_routes_and_options() {
        assert_eq!(
            claim(&Method::GET, "/api/cli/versions"),
            Some(Route::VersionsGet)
        );
        assert_eq!(
            claim(&Method::HEAD, "/api/CLI/Versions/"),
            Some(Route::VersionsGet)
        );
        assert_eq!(
            claim(&Method::OPTIONS, "/api/cli/versions"),
            Some(Route::Options("GET,HEAD"))
        );
        assert_eq!(
            claim(&Method::GET, "/api/cli/install-specs"),
            Some(Route::InstallSpecsGet)
        );
        assert_eq!(
            claim(&Method::POST, "/api/cli/codex/install"),
            Some(Route::InstallPost)
        );
        assert_eq!(
            claim(&Method::POST, "/api/cli/codex/upgrade"),
            Some(Route::UpgradePost)
        );
        assert_eq!(
            claim(&Method::POST, "/api/cli/claude/unpin"),
            Some(Route::UnpinPost)
        );
        assert_eq!(
            claim(&Method::GET, "/api/cli/install-status/cli-install_abc"),
            Some(Route::InstallStatusGet)
        );
        assert_eq!(
            claim(&Method::OPTIONS, "/api/cli/codex/upgrade"),
            Some(Route::Options("POST"))
        );
        assert_eq!(claim(&Method::DELETE, "/api/cli/codex/upgrade"), None);
        assert_eq!(claim(&Method::GET, "/API/cli/versions"), None);
    }

    #[test]
    fn apply_npm_version_rewrites_scoped_and_unscoped_packages() {
        assert_eq!(
            apply_npm_version("npm install -g @anthropic-ai/claude-code", Some("2.1.0")),
            "npm install -g @anthropic-ai/claude-code@2.1.0"
        );
        assert_eq!(
            apply_npm_version("npm install -g opencode-ai", Some("latest")),
            "npm install -g opencode-ai@latest"
        );
        assert_eq!(
            apply_npm_version(
                "brew uninstall --formula codex && npm install -g @openai/codex",
                Some("0.50.0")
            ),
            "brew uninstall --formula codex && npm install -g @openai/codex@0.50.0"
        );
        assert_eq!(
            apply_npm_version(
                "curl -fsSL https://chatgpt.com/codex/install.sh | sh",
                Some("1.0.0")
            ),
            "curl -fsSL https://chatgpt.com/codex/install.sh | sh"
        );
    }

    #[test]
    fn runtime_builds_and_answers_install_specs() {
        let state = CliToolsState::new();
        let reply = state.request("specs", &json!({ "availability": {} }));
        assert_eq!(reply["response"]["status"], 200);
        assert_eq!(reply["response"]["body"]["ok"], true);
        assert!(reply["response"]["body"]["specs"]["claude"]["auto"] == true);
        assert!(reply["response"]["body"]["specs"]["zcode"]["auto"] == false);
    }

    #[test]
    fn apply_env_patch_avoids_duplicate_path_casing_on_windows() {
        let mut env = HashMap::from([
            ("Path".to_owned(), r"C:\Windows\System32".to_owned()),
            ("USERPROFILE".to_owned(), r"C:\Users\pan".to_owned()),
        ]);
        apply_env_patch(
            &mut env,
            &json!({ "PATH": r"C:\Windows\System32;C:\Users\pan\.local\bin" }),
            true,
        );
        assert_eq!(env.len(), 2);
        assert!(!env.contains_key("PATH"));
        assert_eq!(
            env.get("Path").map(String::as_str),
            Some(r"C:\Windows\System32;C:\Users\pan\.local\bin")
        );
    }
}

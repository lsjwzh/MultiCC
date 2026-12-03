//! Agent resource routes retired from Node (`src/routes/agent-resources.js`):
//!
//! * `GET/HEAD /api/agent-resources/skills`
//! * `GET/HEAD /api/agent-presets`
//! * `GET/HEAD /api/agent-presets/:id`
//! * `GET/HEAD /api/agent-resources/claude-sessions`
//! * `DELETE /api/agent-resources/claude-sessions/:project/:id`
//! * `DELETE /api/agent-resources/claude-sessions`
//!
//! The compatibility host serves requests when Node owns session state. The
//! standalone gateway reads resource files on a blocking worker, using the
//! live session and directory tables for workspace roots and delete protection.

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

use axum::body::Body;
use axum::http::{Method, Response};
use multicc_core::js::{self, JsString, JsValue};
use multicc_core::session_records::SessionRecords;
use multicc_core::skills;
use serde_json::{json, Map, Value};

use crate::app::express::{self, RequestCtx};
use crate::app::{App, Route};
use crate::host_port;

/// The host port the Node child serves (`src/routes/host-read-host.js`).
const HOST_PATH: &str = "/api/__host/agent-resources";

/// `/api/agent-resources/skills`.
const SKILLS: &str = "agent-resources/skills";
/// `/api/agent-presets`.
const PRESETS: &str = "agent-presets";
/// `/api/agent-resources/claude-sessions`.
const CLAUDE_SESSIONS: &str = "agent-resources/claude-sessions";

/// `decodeURIComponent`, falling back to the literal text on a malformed
/// escape (the same convention as `model_catalogs`; no client of these routes
/// sends one).
fn decode(raw: &str) -> String {
    super::download::decode_uri_component(raw).unwrap_or_else(|| raw.to_string())
}

/// The `:id` of `/api/agent-presets/:id`, keeping its case. `rest` is the path
/// after `/api/` with one optional trailing slash removed.
fn preset_id(rest: &str) -> Option<String> {
    const HEAD: &str = "agent-presets/";
    if rest.len() <= HEAD.len() {
        return None;
    }
    if !rest.as_bytes()[..HEAD.len()].eq_ignore_ascii_case(HEAD.as_bytes()) {
        return None;
    }
    let raw = &rest[HEAD.len()..];
    if raw.contains('/') {
        return None;
    }
    Some(decode(raw))
}

/// The decoded `:id` of `/api/agent-presets/:id` for a raw request path.
pub fn preset_id_from_path(path: &str) -> Option<String> {
    let rest = path.strip_prefix("/api/")?;
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    preset_id(rest)
}

/// The decoded `:project` and `:id` of
/// `/api/agent-resources/claude-sessions/:project/:id`, each exactly one
/// non-empty segment.
fn session_delete_params(rest: &str) -> Option<(String, String)> {
    const HEAD: &str = "agent-resources/claude-sessions/";
    if rest.len() <= HEAD.len() {
        return None;
    }
    if !rest.as_bytes()[..HEAD.len()].eq_ignore_ascii_case(HEAD.as_bytes()) {
        return None;
    }
    let mut segments = rest[HEAD.len()..].split('/');
    let project = segments.next()?;
    let id = segments.next()?;
    if segments.next().is_some() || project.is_empty() || id.is_empty() {
        return None;
    }
    Some((decode(project), decode(id)))
}

/// The decoded `:project`/`:id` of the one-session delete route for a raw
/// request path.
pub fn session_delete_params_from_path(path: &str) -> Option<(String, String)> {
    let rest = path.strip_prefix("/api/")?;
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    session_delete_params(rest)
}

pub fn claim(method: &Method, path: &str) -> Option<Route> {
    let rest = path.strip_prefix("/api/")?;
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    if preset_id(rest).is_some() {
        return match method.as_str() {
            "GET" | "HEAD" => Some(Route::AgentPreset),
            "OPTIONS" => Some(Route::AgentResourcesOptionsGet),
            _ => None,
        };
    }
    if session_delete_params(rest).is_some() {
        return match method.as_str() {
            "DELETE" => Some(Route::AgentClaudeSessionDelete),
            "OPTIONS" => Some(Route::AgentResourcesOptionsDelete),
            _ => None,
        };
    }
    if rest.eq_ignore_ascii_case(SKILLS) {
        return match method.as_str() {
            "GET" | "HEAD" => Some(Route::AgentResourcesSkills),
            "OPTIONS" => Some(Route::AgentResourcesOptionsGet),
            _ => None,
        };
    }
    if rest.eq_ignore_ascii_case(PRESETS) {
        return match method.as_str() {
            "GET" | "HEAD" => Some(Route::AgentPresets),
            "OPTIONS" => Some(Route::AgentResourcesOptionsGet),
            _ => None,
        };
    }
    if rest.eq_ignore_ascii_case(CLAUDE_SESSIONS) {
        return match method.as_str() {
            "GET" | "HEAD" => Some(Route::AgentClaudeSessions),
            "DELETE" => Some(Route::AgentClaudeSessionsPurge),
            // Express collects every method registered on this path, in
            // registration order: the GET route contributes GET,HEAD and the
            // DELETE route then appends DELETE.
            "OPTIONS" => Some(Route::AgentResourcesOptionsShared),
            _ => None,
        };
    }
    None
}

fn unavailable(ctx: &RequestCtx) -> Response<Body> {
    express::json(
        ctx,
        503,
        &json!({
            "error": "agent resources interface is not ready",
            "code": "rust_backend_unavailable",
        }),
        &[],
    )
}

fn presets_unavailable(ctx: &RequestCtx) -> Response<Body> {
    express::json(
        ctx,
        500,
        &json!({ "error": "agent presets unavailable" }),
        &[],
    )
}

fn not_found(ctx: &RequestCtx) -> Response<Body> {
    express::json(ctx, 404, &json!({ "error": "not found" }), &[])
}

async fn host(host_port_num: u16, payload: Value) -> Option<Value> {
    host_port::call(host_port_num, HOST_PATH, &payload)
        .await
        .ok()
}

fn host_ok(answer: &Value) -> bool {
    answer.get("ok") == Some(&Value::Bool(true))
}

/// `GET|HEAD /api/agent-resources/skills`.
pub async fn skills(ctx: &RequestCtx, host_port_num: u16) -> Response<Body> {
    let Some(answer) = host(host_port_num, json!({ "op": "skills" })).await else {
        return unavailable(ctx);
    };
    if !host_ok(&answer) {
        return unavailable(ctx);
    }
    skills_response(ctx, &answer)
}

fn skills_response(ctx: &RequestCtx, answer: &Value) -> Response<Body> {
    let skills = answer
        .get("skills")
        .cloned()
        .unwrap_or_else(|| Value::Array(Vec::new()));
    let mut claude = 0usize;
    let mut codex = 0usize;
    if let Some(items) = skills.as_array() {
        for item in items {
            // `skill.provider === 'claude'` / `=== 'codex'`: strict, case-sensitive.
            match item.get("provider").and_then(Value::as_str) {
                Some("claude") => claude += 1,
                Some("codex") => codex += 1,
                _ => {}
            }
        }
    }
    express::json(
        ctx,
        200,
        &json!({
            "skills": skills,
            "counts": { "claude": claude, "codex": codex },
        }),
        &[],
    )
}

/// `GET|HEAD /api/agent-presets`.
pub async fn presets(ctx: &RequestCtx, host_port_num: u16) -> Response<Body> {
    let Some(answer) = host(host_port_num, json!({ "op": "presets" })).await else {
        return unavailable(ctx);
    };
    if !host_ok(&answer) {
        return presets_unavailable(ctx);
    }
    presets_response(ctx, &answer)
}

fn presets_response(ctx: &RequestCtx, answer: &Value) -> Response<Body> {
    // `{ source, version, generatedAt, categories, featured, presets }` in
    // that order; `JSON.stringify` drops the keys the host left undefined.
    let mut body = Map::new();
    for key in ["source", "version", "generatedAt"] {
        if let Some(value) = answer.get(key) {
            body.insert(key.to_string(), value.clone());
        }
    }
    let categories = answer
        .get("categories")
        .filter(|value| multicc_core::js::serde::truthy(value))
        .cloned()
        .unwrap_or_else(|| Value::Array(Vec::new()));
    body.insert("categories".to_string(), categories);
    let featured = answer
        .get("featured")
        .filter(|value| multicc_core::js::serde::truthy(value))
        .cloned()
        .unwrap_or_else(|| Value::Array(Vec::new()));
    body.insert("featured".to_string(), featured);
    let presets = match answer.get("presets") {
        Some(value @ Value::Array(_)) => value.clone(),
        _ => Value::Array(Vec::new()),
    };
    body.insert("presets".to_string(), presets);
    express::json(ctx, 200, &Value::Object(body), &[])
}

/// `GET|HEAD /api/agent-presets/:id`.
pub async fn preset(ctx: &RequestCtx, host_port_num: u16) -> Response<Body> {
    let Some(id) = preset_id_from_path(&ctx.path) else {
        return not_found(ctx);
    };
    let Some(answer) = host(host_port_num, json!({ "op": "preset", "id": id })).await else {
        return unavailable(ctx);
    };
    if !host_ok(&answer) {
        return presets_unavailable(ctx);
    }
    if answer.get("found") != Some(&Value::Bool(true)) {
        return not_found(ctx);
    }
    let preset = answer.get("preset").cloned().unwrap_or(Value::Null);
    express::json(ctx, 200, &preset, &[])
}

/// `GET|HEAD /api/agent-resources/claude-sessions`.
pub async fn claude_sessions(ctx: &RequestCtx, host_port_num: u16) -> Response<Body> {
    let Some(answer) = host(host_port_num, json!({ "op": "claude-sessions" })).await else {
        return unavailable(ctx);
    };
    if !host_ok(&answer) {
        return unavailable(ctx);
    }
    history_response(ctx, &answer)
}

fn history_response(ctx: &RequestCtx, answer: &Value) -> Response<Body> {
    let sessions = match answer.get("sessions") {
        Some(value @ Value::Array(_)) => value.clone(),
        _ => Value::Array(Vec::new()),
    };
    let items = sessions.as_array().map(Vec::as_slice).unwrap_or(&[]);
    // `sessions.reduce((sum, s) => sum + s.size, 0)`: a missing or non-numeric
    // size poisons the sum to NaN, which `JSON.stringify` emits as `null`.
    let mut total_size = 0.0f64;
    for session in items {
        total_size += session
            .get("size")
            .and_then(Value::as_f64)
            .unwrap_or(f64::NAN);
    }
    let protected_count = items
        .iter()
        .filter(|session| {
            multicc_core::js::serde::truthy(session.get("linked").unwrap_or(&Value::Null))
        })
        .count();
    express::json(
        ctx,
        200,
        &json!({
            "sessions": sessions,
            "count": items.len(),
            "totalSize": multicc_core::js::serde::number_value(total_size),
            "protectedCount": protected_count,
        }),
        &[],
    )
}

/// `DELETE /api/agent-resources/claude-sessions/:project/:id`.
pub async fn delete_session(ctx: &RequestCtx, host_port_num: u16) -> Response<Body> {
    let Some((project, id)) = session_delete_params_from_path(&ctx.path) else {
        return not_found(ctx);
    };
    let answer = host(
        host_port_num,
        json!({ "op": "claude-session-delete", "project": project, "id": id }),
    )
    .await;
    let Some(answer) = answer else {
        return unavailable(ctx);
    };
    remove_response(ctx, &answer)
}

fn remove_response(ctx: &RequestCtx, answer: &Value) -> Response<Body> {
    if host_ok(answer) {
        let mut body = Map::new();
        body.insert("ok".to_string(), Value::Bool(true));
        if let Some(freed) = answer.get("freed") {
            body.insert("freed".to_string(), freed.clone());
        }
        return express::json(ctx, 200, &Value::Object(body), &[]);
    }
    // The retired handler only mapped a *string* error: anything else (a throw,
    // or a non-string error, on which `.includes` would have thrown too) became
    // the generic 500.
    if answer.get("threw") == Some(&Value::Bool(true)) {
        return express::json(ctx, 500, &json!({ "error": "history delete failed" }), &[]);
    }
    match answer.get("error") {
        Some(Value::String(text)) => {
            let status = if text.contains("protected") { 409 } else { 404 };
            express::json(ctx, status, &json!({ "error": text }), &[])
        }
        _ => express::json(ctx, 500, &json!({ "error": "history delete failed" }), &[]),
    }
}

/// `DELETE /api/agent-resources/claude-sessions?olderThanDays=N`.
pub async fn purge_sessions(ctx: &RequestCtx, host_port_num: u16) -> Response<Body> {
    let Some(cutoff) = purge_cutoff(ctx) else {
        return invalid_cutoff(ctx);
    };

    let Some(answer) = host(host_port_num, json!({ "op": "claude-sessions" })).await else {
        return unavailable(ctx);
    };
    if !host_ok(&answer) {
        return unavailable(ctx);
    }
    let sessions = match answer.get("sessions") {
        Some(value @ Value::Array(_)) => value.clone(),
        _ => Value::Array(Vec::new()),
    };

    let mut deleted = 0usize;
    let mut freed = 0.0f64;
    for session in sessions.as_array().map(Vec::as_slice).unwrap_or(&[]) {
        if multicc_core::js::serde::truthy(session.get("linked").unwrap_or(&Value::Null)) {
            continue;
        }
        let updated_ms = session
            .get("updatedAt")
            .and_then(Value::as_str)
            .and_then(date_ms)
            .unwrap_or(f64::NAN);
        if !updated_ms.is_finite() || updated_ms >= cutoff {
            continue;
        }
        // A non-string field is `undefined` on the retired handler's call; the
        // host's remove then saw `undefined`. Keep the call, with an empty
        // string, so the delete still happens exactly once.
        let project = session.get("project").and_then(Value::as_str).unwrap_or("");
        let id = session.get("id").and_then(Value::as_str).unwrap_or("");
        let outcome = host(
            host_port_num,
            json!({ "op": "claude-session-delete", "project": project, "id": id }),
        )
        .await;
        // A per-session failure (or an unreachable host mid-loop) is ignored,
        // exactly like the retired `try { ... } catch (_) {}`.
        if let Some(result) = outcome {
            if host_ok(&result) {
                deleted += 1;
                freed += result
                    .get("freed")
                    .and_then(Value::as_f64)
                    .unwrap_or(f64::NAN);
            }
        }
    }
    express::json(
        ctx,
        200,
        &json!({
            "ok": true,
            "deleted": deleted,
            "freed": multicc_core::js::serde::number_value(freed),
        }),
        &[],
    )
}

/// `new Date(text).getTime()` for the values `Date#toISOString` produces
/// (`2006-01-02T15:04:05.000Z`, parsed as RFC 3339). The other formats
/// `Date.parse` accepts (locale strings, bare dates, numeric offsets without a
/// colon) are not reproduced: every writer of `updatedAt` here uses
/// `toISOString`. Anything unparsable is `NaN`, which skips the session.
fn date_ms(text: &str) -> Option<f64> {
    chrono::DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|date| date.timestamp_millis() as f64)
}

fn purge_cutoff(ctx: &RequestCtx) -> Option<f64> {
    let raw = multicc_core::http_gate::query_string(&multicc_core::http_gate::query_value(
        &ctx.original_url,
        "olderThanDays",
    ));
    let days = multicc_core::js::serde::js_string_to_number(&raw);
    (days.is_finite() && days >= 1.0).then(|| super::now_ms() as f64 - days * 86_400_000.0)
}

fn invalid_cutoff(ctx: &RequestCtx) -> Response<Body> {
    express::json(
        ctx,
        400,
        &json!({"error":"olderThanDays must be at least 1"}),
        &[],
    )
}

enum Resource {
    Skills,
    Presets(Option<String>),
    History,
    Delete(String, String),
    Purge(f64),
}

/// Uses the single registry installed by the daemon for the standalone gateway.
pub async fn handle_from_app(app: &App, ctx: &RequestCtx, route: Route) -> Response<Body> {
    let records = app.session_records();
    handle_resource(app, ctx, route, move |paths, resource| {
        if let Resource::Presets(id) = resource {
            paths.presets(id.as_deref())
        } else {
            let records = records?;
            paths.answer_from_records(resource, records.as_ref())
        }
    })
    .await
}

/// Compatibility entry point for callers that already supply a session
/// projection. Directory roots still come from the App's shared registry.
pub async fn handle_local(
    app: &App,
    ctx: &RequestCtx,
    route: Route,
    with_records: impl FnOnce(&mut dyn FnMut(&[Value]) -> Result<Value, String>) -> Result<Value, String>
        + Send
        + 'static,
) -> Response<Body> {
    let owner = app.session_records();
    handle_resource(app, ctx, route, move |paths, resource| match resource {
        Resource::Presets(id) => paths.presets(id.as_deref()),
        Resource::Skills => {
            let mut roots: Vec<_> = owner?.read(|tables| {
                tables
                    .directories
                    .values()
                    .filter_map(|row| record_path(row, "path"))
                    .collect()
            })?;
            with_records(&mut |records| {
                roots.extend(
                    records
                        .iter()
                        .filter_map(|session| path_field(session, "worktreePath")),
                );
                Ok(Value::Null)
            })?;
            paths.installed(roots)
        }
        Resource::History => {
            let mut linked = HashSet::new();
            with_records(&mut |records| {
                linked = linked_projection(records);
                Ok(Value::Null)
            })?;
            Ok(paths.history(&linked))
        }
        Resource::Delete(project, id) => with_records(&mut |records| {
            remove_local(
                &paths.home.join(".claude"),
                &project,
                &id,
                &linked_projection(records),
            )
        }),
        Resource::Purge(cutoff) => with_records(&mut |records| {
            let linked = linked_projection(records);
            let home = paths.home.join(".claude");
            Ok(purge_local(&home, cutoff, &linked, |project, id| {
                remove_local(&home, project, id, &linked)
            }))
        }),
    })
    .await
}

async fn handle_resource(
    app: &App,
    ctx: &RequestCtx,
    route: Route,
    answer: impl FnOnce(ResourcePaths, Resource) -> Result<Value, String> + Send + 'static,
) -> Response<Body> {
    let resource = match route {
        Route::AgentResourcesSkills => Resource::Skills,
        Route::AgentPresets => Resource::Presets(None),
        Route::AgentPreset => match preset_id_from_path(&ctx.path) {
            Some(id) => Resource::Presets(Some(id)),
            None => return not_found(ctx),
        },
        Route::AgentClaudeSessions => Resource::History,
        Route::AgentClaudeSessionDelete => match session_delete_params_from_path(&ctx.path) {
            Some((project, id)) => Resource::Delete(project, id),
            None => return not_found(ctx),
        },
        Route::AgentClaudeSessionsPurge => match purge_cutoff(ctx) {
            Some(cutoff) => Resource::Purge(cutoff),
            None => return invalid_cutoff(ctx),
        },
        _ => return not_found(ctx),
    };
    let paths = ResourcePaths {
        data: app.data_root.clone(),
        package: app.package_root.clone(),
        home: app.home_dir.clone(),
    };
    let result = tokio::task::spawn_blocking(move || answer(paths, resource)).await;
    let result = match result {
        Ok(Ok(answer)) => answer,
        Ok(Err(_)) | Err(_) => {
            let error = match route {
                Route::AgentPresets | Route::AgentPreset => return presets_unavailable(ctx),
                Route::AgentClaudeSessionDelete => "history delete failed",
                _ => "agent resources unavailable",
            };
            return express::error(ctx, 500, error);
        }
    };
    match route {
        Route::AgentResourcesSkills => skills_response(ctx, &result),
        Route::AgentPresets => presets_response(ctx, &result),
        Route::AgentPreset if result.is_null() => not_found(ctx),
        Route::AgentClaudeSessions => history_response(ctx, &result),
        Route::AgentClaudeSessionDelete => remove_response(ctx, &result),
        _ => express::json(ctx, 200, &result, &[]),
    }
}

struct ResourcePaths {
    data: PathBuf,
    package: PathBuf,
    home: PathBuf,
}

impl ResourcePaths {
    fn answer_from_records(
        &self,
        resource: Resource,
        records: &SessionRecords,
    ) -> Result<Value, String> {
        match resource {
            Resource::Skills => {
                let roots = records.read(|tables| {
                    tables
                        .directories
                        .values()
                        .filter_map(|row| record_path(row, "path"))
                        .chain(
                            tables
                                .sessions
                                .values()
                                .filter_map(|row| record_path(row, "worktreePath")),
                        )
                        .collect()
                })?;
                self.installed(roots)
            }
            Resource::Presets(id) => self.presets(id.as_deref()),
            Resource::History => {
                let linked = owned_linked_sessions(records)?;
                Ok(self.history(&linked))
            }
            Resource::Delete(project, id) => self.remove_with_records(records, &project, &id),
            Resource::Purge(cutoff) => {
                let linked = owned_linked_sessions(records)?;
                let home = self.home.join(".claude");
                Ok(purge_local(&home, cutoff, &linked, |project, id| {
                    self.remove_with_records(records, project, id)
                }))
            }
        }
    }

    fn installed(&self, projects: Vec<PathBuf>) -> Result<Value, String> {
        let mut roots = vec![
            std::env::current_dir().map_err(|error| error.to_string())?,
            self.package.clone(),
        ];
        roots.extend(projects);
        let bundle = skills::BundledSkills::new(self.package.join("skills"));
        let mut installed = skills::installed(&self.home, &roots, &bundle);
        if let Some(rows) = installed.as_array_mut() {
            rows.sort_by_cached_key(|skill| {
                let provider = skill["provider"].as_str().unwrap_or_default();
                let name = skill["name"].as_str().unwrap_or_default();
                (provider.to_owned(), name.to_lowercase())
            });
        }
        Ok(json!({"skills":installed}))
    }

    fn history(&self, linked: &HashSet<String>) -> Value {
        json!({"sessions":js::to_serde(&skills::history(&self.home.join(".claude"), linked))})
    }

    fn remove_with_records(
        &self,
        records: &SessionRecords,
        project: &str,
        id: &str,
    ) -> Result<Value, String> {
        records.read(|tables| {
            // Hold the authoritative read guard until this deletion finishes,
            // so another request cannot link the history after the check.
            let linked = tables
                .sessions
                .values()
                .filter_map(claude_native_id)
                .any(|value| value == id);
            let protected = linked.then(|| id.to_owned()).into_iter().collect();
            remove_local(&self.home.join(".claude"), project, id, &protected)
        })?
    }

    fn presets(&self, wanted: Option<&str>) -> Result<Value, String> {
        let bytes = std::fs::read(self.package.join("public/agent-presets.json"))
            .map_err(|error| error.to_string())?;
        let mut data: Value = serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
        let Some(presets) = data["presets"].as_array_mut() else {
            return Err("invalid agent presets".into());
        };
        let providers = multicc_core::provider_catalog_snapshot::read(&self.data, &self.home)
            .map(|snapshot| snapshot.providers)
            .unwrap_or_default();
        let commander: Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../addon/src/agent_resources/commander.json"
        )))
        .map_err(|error| error.to_string())?;
        for preset in presets {
            if wanted.is_some_and(|id| preset["id"] != id) {
                continue;
            }
            if preset["id"] == commander["AGENT_COMMANDER_PRESET_ID"] {
                preset["description"] = json!("Route-first workspace entrypoint: prefers Worker routing while allowing light local analysis.");
                preset["vibe"] = json!("Prefers durable worker routing, but may handle lightweight planning or checks itself.");
                preset["prompt"] = commander["COMMANDER_ROUTER_PROMPT"].clone();
                preset["defaultEffort"] = json!("high");
                preset["defaultModelNote"] =
                    json!("route-first role; host enforces delivery and worker scaling");
            }
            enrich_preset(preset, &providers);
            if wanted.is_some() {
                return Ok(preset.clone());
            }
            if let Some(row) = preset.as_object_mut() {
                row.shift_remove("prompt");
            }
        }
        Ok(if wanted.is_some() { Value::Null } else { data })
    }
}

fn record_text<'a>(row: &'a JsValue, key: &str) -> Option<&'a JsString> {
    match row.get(key)? {
        JsValue::String(value) if !value.is_empty() => Some(value),
        _ => None,
    }
}

fn record_path(row: &JsValue, key: &str) -> Option<PathBuf> {
    record_text(row, key).map(|value| PathBuf::from(value.to_string_lossy()))
}

fn claude_native_id(row: &JsValue) -> Option<&JsString> {
    if record_text(row, "cli").is_some_and(|cli| cli != "claude") {
        return None;
    }
    record_text(row, "cliSessionId")
}

fn owned_linked_sessions(records: &SessionRecords) -> Result<HashSet<String>, String> {
    records.read(|tables| {
        tables
            .sessions
            .values()
            .filter_map(claude_native_id)
            .map(JsString::to_string_lossy)
            .collect()
    })
}

fn linked_projection(records: &[Value]) -> HashSet<String> {
    records
        .iter()
        .filter_map(|session| {
            let cli = session["cli"]
                .as_str()
                .filter(|cli| !cli.is_empty())
                .unwrap_or("claude");
            (cli == "claude")
                .then(|| session["cliSessionId"].as_str().map(str::to_owned))
                .flatten()
        })
        .collect()
}

fn purge_local(
    home: &Path,
    cutoff: f64,
    linked: &HashSet<String>,
    mut remove: impl FnMut(&str, &str) -> Result<Value, String>,
) -> Value {
    let sessions = js::to_serde(&skills::history(home, linked));
    let mut deleted = 0usize;
    let mut freed = 0u64;
    for row in sessions.as_array().into_iter().flatten() {
        let (Some(project), Some(id)) = (row["project"].as_str(), row["id"].as_str()) else {
            continue;
        };
        if linked.contains(id)
            || !row["updatedAt"]
                .as_str()
                .and_then(date_ms)
                .is_some_and(|when| when < cutoff)
        {
            continue;
        }
        if let Ok(result) = remove(project, id) {
            if host_ok(&result) {
                deleted += 1;
                freed = freed.saturating_add(result["freed"].as_u64().unwrap_or_default());
            }
        }
    }
    json!({"ok":true,"deleted":deleted,"freed":freed})
}

fn path_field(value: &Value, key: &str) -> Option<PathBuf> {
    value[key]
        .as_str()
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
}

fn enrich_preset(preset: &mut Value, providers: &[Value]) {
    if !preset.is_object() {
        return;
    }
    let cli = if preset["defaultCli"] == "claude" {
        "claude"
    } else {
        "codex"
    };
    let key = preset["defaultProviderKey"]
        .as_str()
        .unwrap_or_default()
        .to_lowercase();
    let model = preset["defaultModel"].as_str().unwrap_or_default().trim();
    let mut fallback = None;
    let mut selected = None;
    for row in providers.iter().filter(|row| row["appType"] == cli) {
        let name = row["name"].as_str().unwrap_or_default().to_lowercase();
        let options = row["modelOptions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str);
        match key.as_str() {
            "openai-codex" => {
                if ["openai", "官方", "official"]
                    .iter()
                    .any(|pattern| name.contains(*pattern))
                {
                    selected = Some(row);
                    break;
                }
                if fallback.is_none()
                    && options
                        .into_iter()
                        .any(|name| name.to_ascii_lowercase().starts_with("gpt-"))
                {
                    fallback = Some(row);
                }
            }
            "xf-maas-coding" => {
                if !model.is_empty() && options.into_iter().any(|candidate| candidate == model) {
                    selected = Some(row);
                    break;
                }
                if fallback.is_none()
                    && ["讯飞", "xf", "maas"]
                        .iter()
                        .any(|pattern| name.contains(*pattern))
                {
                    fallback = Some(row);
                }
            }
            _ => break,
        }
    }
    let selected = selected.or(fallback);
    preset["defaultProviderId"] = selected.map(|row| row["id"].clone()).unwrap_or(Value::Null);
    preset["defaultProviderName"] = selected
        .map(|row| {
            row.get("name")
                .filter(|name| multicc_core::js::serde::truthy(name))
                .unwrap_or(&row["id"])
                .clone()
        })
        .unwrap_or(Value::Null);
}

fn remove_local(
    home: &Path,
    project: &str,
    id: &str,
    linked: &HashSet<String>,
) -> Result<Value, String> {
    let mut components = Path::new(project).components();
    let allowed = project == "."
        || (matches!(components.next(), Some(Component::Normal(_))) && components.next().is_none());
    let missing = || json!({"ok":false,"error":"Claude session not found"});
    let Some(path) = skills::history_file(home, project, id).filter(|_| allowed) else {
        return Ok(missing());
    };
    if project != "."
        && !path.parent().is_some_and(|dir| {
            std::fs::symlink_metadata(dir).is_ok_and(|metadata| metadata.is_dir())
        })
    {
        return Ok(missing());
    }
    if !std::fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_file()) {
        return Ok(missing());
    }
    skills::remove(home, project, id, linked).map_err(|failure| failure.error.to_string())
}

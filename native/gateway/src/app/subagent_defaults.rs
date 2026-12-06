//! `GET/HEAD /api/subagent-defaults` and `POST /api/subagent-defaults/sync`,
//! retired from `src/routes/subagent-defaults.js`.
//!
//! Routing, request parsing, validation, planning, response assembly and error
//! mapping are all here; `multicc_core::subagent_defaults` owns the rules. The
//! only Node side left is the host port ([`crate::host_port`]): the in-process
//! session table projection, provider-store facts, the atomic write of
//! `provider-defaults.json` (plus the live object Node keeps), and per-session
//! `applySessionPatch` / `previewSessionPatch`. See
//! `src/routes/subagent-defaults-host.js` for that side.
//!
//! Node used to answer each request to completion on one thread; the handler
//! body had no await, so two concurrent syncs never interleaved. The process
//! mutex keeps that property across the host round trips.

use std::path::Path;
use std::sync::Arc;

use axum::body::Body;
use axum::http::Response;
use multicc_core::js::serde::js_string_or_empty;
use multicc_core::js::string::js_trim;
use multicc_core::provider_defaults_store::ProviderDefaultsStore;
use multicc_core::subagent_defaults;
use multicc_core::{
    js, provider_catalog, provider_routing, provider_store, provider_writes, session_create_record,
};
use serde_json::{json, Map, Value};

use crate::app::express::{self, RequestCtx};
use crate::app::App;
use crate::host_port;

/// Response is a UI payload, not an export: a 400-session fleet must not turn
/// one dialog into a multi-megabyte frame.
pub const MAX_RESULTS: usize = 200;

/// The host port the Node child serves (`src/routes/subagent-defaults-host.js`).
const HOST_PATH: &str = "/api/__host/subagent-defaults";

fn family_for_cli(cli: &str) -> Option<&'static str> {
    match cli {
        "claude" | "claude-exp" => Some("claude"),
        "codex" | "codex-exp" => Some("codex"),
        _ => None,
    }
}

/// `value && typeof value === 'object' && !Array.isArray(value)`.
fn route_or_null(value: Option<&Value>) -> Option<&Map<String, Value>> {
    value.and_then(Value::as_object)
}

fn unavailable(ctx: &RequestCtx) -> Response<Body> {
    express::json(
        ctx,
        503,
        &json!({
            "error": "子任务默认线路接口尚未就绪，请更新原生模块",
            "code": "rust_backend_unavailable",
        }),
        &[],
    )
}

fn read_native_subagent_defaults(root: &Path) -> Result<Value, String> {
    let store = ProviderDefaultsStore::open(root.join("provider-defaults.json"));
    Ok(js::to_serde(&store.get("subagent")))
}

fn persist_native_subagent_defaults(root: &Path, defaults: &Value) -> Result<(), String> {
    let file = root.join("provider-defaults.json");
    let _lock = provider_store::lock(&file)?;
    let mut store = ProviderDefaultsStore::open(file);
    store.set("subagent", js::from_serde(defaults));
    store.commit(store.snapshot()).map_err(str::to_owned)
}

fn project_native_session(raw: &Value) -> Value {
    let mut desired = raw.clone();
    let pending = &raw["pendingConfiguration"];
    if let Some(pending_cli) = pending["cli"].as_str().filter(|s| !s.is_empty()) {
        desired["cli"] = json!(pending_cli);
    }
    if let Some(profile) = pending["profile"].as_object() {
        if let Some(map) = desired.as_object_mut() {
            map.extend(profile.clone());
        }
    }
    let id = js_string_or_empty(raw.get("id"));
    let name = raw
        .get("label")
        .filter(|v| js::serde::truthy(v))
        .or_else(|| raw.get("name").filter(|v| js::serde::truthy(v)))
        .or_else(|| raw.get("id"))
        .map(|v| js_string_or_empty(Some(v)))
        .unwrap_or_default();
    let mut subagent = desired.get("subagent").cloned().unwrap_or(Value::Null);
    if let Some(obj) = subagent.as_object_mut() {
        if obj.get("inherited").is_none()
            && obj.get("source").and_then(Value::as_str) == Some("inherited")
        {
            obj.insert("inherited".to_owned(), Value::Bool(true));
        }
    }
    json!({
        "id": id,
        "name": name,
        "cli": desired.get("cli").and_then(Value::as_str).unwrap_or(""),
        "kind": desired.get("kind").and_then(Value::as_str).unwrap_or(""),
        "type": desired.get("type").cloned().unwrap_or(Value::Null),
        "ephemeral": desired.get("ephemeral") == Some(&Value::Bool(true)),
        "loginFlow": desired.get("loginFlow").cloned().unwrap_or(Value::Null),
        "provider": desired.get("provider").cloned().unwrap_or(Value::Null),
        "subagent": subagent,
        "pending": js::serde::truthy(pending),
    })
}

fn provider_rows(root: &Path) -> Result<Vec<Value>, String> {
    let file = root.join("providers.json");
    let raw = provider_store::read(&file)?;
    provider_store::records(&raw)
}

fn codex_row_official(id: &str, row: Option<&Value>) -> bool {
    id == "codex-official"
        || provider_catalog::is_official_provider_id("codex", Some(&json!(id)))
        || id.starts_with("codex-native:")
        || row.is_some_and(|p| {
            p["isOfficial"] == true
                || p["builtinOfficial"] == true
                || p["authMode"].as_str() == Some("oauth")
                || p["settingsConfig"]["authMode"].as_str() == Some("oauth")
        })
}

fn codex_row_proxyable(rows: &[Value], id: &str, depth: usize) -> bool {
    if depth > 4 {
        return false;
    }
    let row = rows
        .iter()
        .find(|p| p["id"].as_str() == Some(id) && p["appType"].as_str() == Some("codex"));
    if codex_row_official(id, row) {
        return true;
    }
    let Some(row) = row else {
        return false;
    };
    if let Some(members) = row["virtual"]["members"].as_array() {
        return members.iter().any(|m| {
            m["id"]
                .as_str()
                .is_some_and(|mid| codex_row_proxyable(rows, mid, depth + 1))
        });
    }
    let cfg = provider_routing::config(row);
    let toml_base = provider_writes::toml_value(cfg.get("config"), "base_url");
    let base = provider_routing::nonempty(
        provider_routing::strval(&cfg["proxyTarget"]["originalBaseUrl"]),
        provider_routing::nonempty(&toml_base, provider_routing::strval(&cfg["baseUrl"])),
    );
    let trimmed = base.trim();
    trimmed.starts_with("http://") || trimmed.starts_with("https://")
}

fn native_provider_facts(
    root: &Path,
    home: &Path,
    family: &str,
    provider_id: &str,
) -> Result<(bool, bool, bool), String> {
    for kind in ["claude", "codex"] {
        if provider_id != format!("{kind}-official")
            && provider_catalog::is_official_provider_id(kind, Some(&json!(provider_id)))
        {
            if family != kind {
                return Ok((false, false, false));
            }
            let exists = provider_catalog::lookup(root, home, family, provider_id)
                .map(|row| row.is_some())
                .map_err(|()| "provider lookup failed".to_owned())?;
            return Ok(if family == "codex" {
                (exists, exists, exists)
            } else {
                (exists, false, false)
            });
        }
    }
    let rows = provider_rows(root)?;
    let valid = provider_id == format!("{family}-official")
        || provider_id == format!("{family}-native:default")
        || (session_create_record::is_vendor_native_line(provider_id)
            && provider_id.starts_with(&format!("{family}-native:")))
        || rows.iter().any(|row| {
            row["id"].as_str() == Some(provider_id)
                && (row["appType"].as_str() == Some(family)
                    || row["appType"].is_null()
                    || row["compatibleClis"]
                        .as_array()
                        .is_some_and(|clis| clis.iter().any(|c| c == family)))
        });
    if family != "codex" {
        return Ok((valid, false, false));
    }
    let row = rows
        .iter()
        .find(|p| p["id"].as_str() == Some(provider_id) && p["appType"].as_str() == Some("codex"));
    let official = codex_row_official(provider_id, row);
    let proxyable = codex_row_proxyable(&rows, provider_id, 0);
    Ok((valid, proxyable, official))
}

fn clean_patch_detail(error: &str) -> String {
    error
        .strip_prefix("HTTP:")
        .and_then(|rest| rest.split_once(':'))
        .and_then(|(_, body)| serde_json::from_str::<Value>(body).ok())
        .and_then(|value| value["error"].as_str().map(str::to_owned))
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| "session patch rejected".to_owned())
}

/// `GET /api/subagent-defaults`: the stored defaults, normalized by Rust.
pub async fn get(app: &Arc<App>, ctx: &RequestCtx, host: u16) -> Response<Body> {
    let _serialized = app.subagent_defaults.lock().await;
    let stored = if !app.node_enabled {
        let root = app.data_root.clone();
        match tokio::task::spawn_blocking(move || read_native_subagent_defaults(&root)).await {
            Ok(Ok(value)) => value,
            _ => return express::error(ctx, 500, "subagent defaults read failed"),
        }
    } else {
        let state = match host_port::call(host, HOST_PATH, &json!({ "op": "state" })).await {
            Ok(value) => value,
            Err(_) => return unavailable(ctx),
        };
        state.get("subagent").cloned().unwrap_or(Value::Null)
    };
    let normalized = match subagent_defaults::normalize(&json!({ "stored": stored }).to_string()) {
        Ok(text) => text,
        Err(_) => return unavailable(ctx),
    };
    let defaults: Value = match serde_json::from_str(&normalized) {
        Ok(value) => value,
        Err(_) => return unavailable(ctx),
    };
    express::json(
        ctx,
        200,
        &json!({
            "ok": true,
            "defaults": {
                "claude": default_state(&defaults["claude"]),
                "codex": default_state(&defaults["codex"]),
            },
        }),
        &[],
    )
}

/// A normalized default, or `null`.
fn default_state(value: &Value) -> Value {
    if value.is_null() {
        Value::Null
    } else {
        value.clone()
    }
}

fn object_or_empty(body: &Value) -> Option<&Map<String, Value>> {
    body.as_object()
}

/// `body.dryRun === true || body.dryRun === '1' || body.dryRun === 'true'`.
fn dry_run(body: Option<&Map<String, Value>>) -> bool {
    match body.and_then(|object| object.get("dryRun")) {
        Some(Value::Bool(true)) => true,
        Some(Value::String(text)) => text == "1" || text == "true",
        _ => false,
    }
}

/// `POST /api/subagent-defaults/sync`.
pub async fn sync(app: &Arc<App>, ctx: &RequestCtx, body: &Value, host: u16) -> Response<Body> {
    let _serialized = app.subagent_defaults.lock().await;
    let object = object_or_empty(body);
    let cli = match object.and_then(|object| object.get("cli")) {
        Some(Value::String(text)) => js_trim(text).to_owned(),
        _ => String::new(),
    };
    let dry = dry_run(object);
    let family = family_for_cli(&cli);
    let raw_target = object.and_then(|object| object.get("subagent"));
    let raw_provider = route_or_null(raw_target)
        .and_then(|target| target.get("providerId"))
        .map(|value| js_trim(&js_string_or_empty(Some(value))).to_owned())
        .unwrap_or_default();

    let (stored_defaults, sessions, native_rows): (
        Value,
        Value,
        std::collections::HashMap<String, Value>,
    ) = if !app.node_enabled {
        let root = app.data_root.clone();
        let owner = match app.session_records() {
            Ok(owner) => owner,
            Err(_) => return unavailable(ctx),
        };
        let loaded = tokio::task::spawn_blocking(move || -> Result<_, String> {
            let subagent = read_native_subagent_defaults(&root)?;
            let raw_rows: Vec<Value> =
                owner.read(|tables| tables.sessions.values().map(js::to_serde).collect())?;
            let mut by_id = std::collections::HashMap::with_capacity(raw_rows.len());
            let mut projected = Vec::with_capacity(raw_rows.len());
            for row in raw_rows {
                let projected_row = project_native_session(&row);
                if let Some(id) = row.get("id").and_then(Value::as_str) {
                    by_id.insert(id.to_owned(), row);
                }
                projected.push(projected_row);
            }
            Ok((subagent, Value::Array(projected), by_id))
        })
        .await;
        match loaded {
            Ok(Ok(tuple)) => tuple,
            _ => return express::error(ctx, 500, "subagent defaults state read failed"),
        }
    } else {
        let state = match host_port::call(host, HOST_PATH, &json!({ "op": "state" })).await {
            Ok(value) => value,
            Err(_) => return unavailable(ctx),
        };
        (
            state.get("subagent").cloned().unwrap_or(Value::Null),
            state
                .get("sessions")
                .cloned()
                .unwrap_or_else(|| Value::Array(Vec::new())),
            std::collections::HashMap::new(),
        )
    };

    // Host facts only: the provider store and the Codex HTTP-proxy capability.
    let mut provider_valid = false;
    let mut provider_proxyable = false;
    let mut provider_official = false;
    if let (Some(family), false) = (family, raw_provider.is_empty()) {
        if !app.node_enabled {
            let root = app.data_root.clone();
            let home = app.home_dir.clone();
            let family = family.to_owned();
            let provider_id = raw_provider.clone();
            match tokio::task::spawn_blocking(move || {
                native_provider_facts(&root, &home, &family, &provider_id)
            })
            .await
            {
                Ok(Ok((valid, proxyable, official))) => {
                    provider_valid = valid;
                    provider_proxyable = proxyable;
                    provider_official = official;
                }
                _ => return express::error(ctx, 500, "provider facts read failed"),
            }
        } else {
            let facts = match host_port::call(
                host,
                HOST_PATH,
                &json!({ "op": "facts", "family": family, "providerId": raw_provider }),
            )
            .await
            {
                Ok(value) => value,
                Err(_) => return unavailable(ctx),
            };
            provider_valid = facts.get("valid").and_then(Value::as_bool) == Some(true);
            provider_proxyable = facts.get("proxyable").and_then(Value::as_bool) == Some(true);
            provider_official = facts.get("official").and_then(Value::as_bool) == Some(true);
        }
    }

    let plan_input = json!({
        "cli": cli,
        "subagent": raw_target.cloned().unwrap_or(Value::Null),
        "providerValid": provider_valid,
        "providerProxyable": provider_proxyable,
        "providerOfficial": provider_official,
        "defaults": stored_defaults,
        "sessions": sessions,
    });
    let plan: Value = match subagent_defaults::plan_sync(&plan_input.to_string()) {
        Ok(text) => match serde_json::from_str(&text) {
            Ok(value) => value,
            Err(_) => return unavailable(ctx),
        },
        Err(_) => return unavailable(ctx),
    };
    let status = plan.get("status").and_then(Value::as_u64).unwrap_or(400);
    if status != 200 {
        return express::json(
            ctx,
            u16::try_from(status).unwrap_or(400),
            &json!({
                "error": plan
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("invalid subagent sync request"),
                "code": plan
                    .get("code")
                    .and_then(Value::as_str)
                    .unwrap_or("invalid_subagent"),
            }),
            &[],
        );
    }

    let target_route = plan
        .get("subagent")
        .filter(|value| value.is_object())
        .cloned();
    let plan_defaults = plan.get("defaults").cloned().unwrap_or(Value::Null);
    let planned_defaults = json!({
        "claude": default_state(&plan_defaults["claude"]),
        "codex": default_state(&plan_defaults["codex"]),
    });

    // Persist first: a failed write must leave the file and every session
    // exactly as they were, so the defaults land before the first PATCH.
    if !dry {
        let ok = if !app.node_enabled {
            let root = app.data_root.clone();
            let to_save = planned_defaults.clone();
            matches!(
                tokio::task::spawn_blocking(move || {
                    persist_native_subagent_defaults(&root, &to_save)
                })
                .await,
                Ok(Ok(()))
            )
        } else {
            let saved = host_port::call(
                host,
                HOST_PATH,
                &json!({ "op": "persist", "defaults": planned_defaults.clone() }),
            )
            .await;
            matches!(saved, Ok(ref value) if value.get("ok").and_then(Value::as_bool) == Some(true))
        };
        if !ok {
            return express::json(
                ctx,
                500,
                &json!({ "error": "无法保存子任务默认线路", "code": "save_failed" }),
                &[],
            );
        }
    }

    let mut applied: Vec<Value> = Vec::new();
    let mut deferred: Vec<Value> = Vec::new();
    let mut skipped: Vec<Value> = Vec::new();
    let mut unchanged: Vec<Value> = Vec::new();
    let mut kept: Vec<Value> = Vec::new();

    // One session failing (rejected, or its patch throwing) must not hide what
    // already happened to the others: by now the defaults are saved and earlier
    // sessions are patched, so every failure is reported per session instead.
    for entry in plan
        .get("targets")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
    {
        let session_id = entry.get("sessionId").and_then(Value::as_str).unwrap_or("");
        if session_id.is_empty() {
            continue;
        }
        let base = base_entry(entry, session_id);
        let pending = entry.get("pending").and_then(Value::as_bool) == Some(true);
        if !app.node_enabled {
            let Some(row) = native_rows.get(session_id) else {
                skipped.push(session_entry(
                    &base,
                    "skipped",
                    Some("patch_rejected"),
                    Some("session not found"),
                ));
                continue;
            };
            let patch_body = match target_route.as_ref() {
                Some(route) => json!({ "subagent": route, "subagentInherited": true }),
                None => json!({ "subagent": Value::Null }),
            };
            let outcome = super::session_routes::patch_provider_session(
                app,
                session_id,
                row,
                &patch_body,
                dry,
                false,
            )
            .await;
            match outcome {
                Ok(value)
                    if (dry && pending)
                        || value.get("deferred").and_then(Value::as_bool) == Some(true) =>
                {
                    deferred.push(session_entry(&base, "deferred", None, None));
                }
                Ok(_) => applied.push(session_entry(&base, "applied", None, None)),
                Err(error) => {
                    let detail = clean_patch_detail(&error);
                    skipped.push(session_entry(
                        &base,
                        "skipped",
                        Some("patch_rejected"),
                        Some(&detail),
                    ));
                }
            }
            continue;
        }
        let outcome = host_port::call(
            host,
            HOST_PATH,
            &json!({
                "op": "patch",
                "sessionId": session_id,
                "subagent": target_route.clone().unwrap_or(Value::Null),
                "dryRun": dry,
            }),
        )
        .await;
        match outcome {
            // The host has no preview runtime: the one deferral a dry run can
            // know without it is an already staged configuration.
            Ok(value) if value.get("compat").and_then(Value::as_bool) == Some(true) => {
                if dry && pending {
                    deferred.push(session_entry(&base, "deferred", None, None));
                } else {
                    applied.push(session_entry(&base, "applied", None, None));
                }
            }
            Ok(value) if value.get("status").and_then(Value::as_u64) != Some(200) => {
                let detail = value
                    .get("detail")
                    .and_then(Value::as_str)
                    .filter(|text| !text.is_empty())
                    .unwrap_or("session patch rejected");
                skipped.push(session_entry(
                    &base,
                    "skipped",
                    Some("patch_rejected"),
                    Some(detail),
                ));
            }
            Ok(value)
                if (dry && pending)
                    || (!dry && value.get("deferred").and_then(Value::as_bool) == Some(true)) =>
            {
                deferred.push(session_entry(&base, "deferred", None, None));
            }
            // A transport failure is an error from the patcher's point of view;
            // it reads exactly like a patch that threw.
            Err(_) => skipped.push(session_entry(
                &base,
                "skipped",
                Some("patch_rejected"),
                Some("session patch rejected"),
            )),
            Ok(_) => applied.push(session_entry(&base, "applied", None, None)),
        }
    }
    for entry in plan
        .get("skipped")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
    {
        let session_id = entry.get("sessionId").and_then(Value::as_str).unwrap_or("");
        let base = base_entry(entry, session_id);
        let reason = entry
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("patch_rejected");
        skipped.push(session_entry(&base, "skipped", Some(reason), None));
    }
    for (list, bucket, outcome) in [
        (plan.get("unchanged"), &mut unchanged, "unchanged"),
        (plan.get("kept"), &mut kept, "kept"),
    ] {
        for entry in list
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[])
        {
            let session_id = entry.get("sessionId").and_then(Value::as_str).unwrap_or("");
            bucket.push(session_entry(
                &base_entry(entry, session_id),
                outcome,
                None,
                None,
            ));
        }
    }

    let listed = applied
        .iter()
        .chain(deferred.iter())
        .chain(skipped.iter())
        .chain(unchanged.iter())
        .chain(kept.iter())
        .count();
    let mut sessions: Vec<Value> = Vec::with_capacity(listed.min(MAX_RESULTS));
    for entry in applied
        .iter()
        .chain(deferred.iter())
        .chain(skipped.iter())
        .chain(unchanged.iter())
        .chain(kept.iter())
    {
        if sessions.len() == MAX_RESULTS {
            break;
        }
        sessions.push(entry.clone());
    }

    express::json(
        ctx,
        200,
        &json!({
            "ok": true,
            "dryRun": dry,
            "family": plan.get("family").cloned().unwrap_or(Value::Null),
            "subagent": target_route.unwrap_or(Value::Null),
            "defaults": planned_defaults,
            "counts": {
                "applied": applied.len(),
                "deferred": deferred.len(),
                "unchanged": unchanged.len(),
                "skipped": skipped.len(),
                "kept": kept.len(),
            },
            "sessions": sessions,
            "truncated": listed > MAX_RESULTS,
        }),
        &[],
    )
}

/// `{ sessionId, sessionName, cli }` from a plan entry.
fn base_entry(entry: &Value, session_id: &str) -> Value {
    json!({
        "sessionId": session_id,
        "sessionName": entry.get("sessionName").cloned().unwrap_or(Value::Null),
        "cli": entry.get("cli").cloned().unwrap_or(Value::Null),
    })
}

/// `{ ...base, outcome, ...(reason ? {reason} : {}), ...(detail ? {detail} : {}) }`.
fn session_entry(base: &Value, outcome: &str, reason: Option<&str>, detail: Option<&str>) -> Value {
    let mut object = Map::new();
    for (key, value) in base.as_object().into_iter().flatten() {
        object.insert(key.clone(), value.clone());
    }
    object.insert("outcome".to_owned(), Value::String(outcome.to_owned()));
    if let Some(reason) = reason {
        object.insert("reason".to_owned(), Value::String(reason.to_owned()));
    }
    if let Some(detail) = detail {
        object.insert("detail".to_owned(), Value::String(detail.to_owned()));
    }
    Value::Object(object)
}

use std::{
    ffi::{OsStr, OsString},
    future::Future,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
};

use axum::{body::Body, http::Response};
use multicc_core::{
    chat_history_file, cli_capability, cli_switch,
    docs_memory_routes::WORKTREE_SUBDIR,
    js::{self, JsString, JsValue as V},
    provider_catalog, quota_guard, random_id, session_create_record as create_rules,
    session_pending_configuration::CONFIG_FIELDS,
    session_records::{iso_timestamp_now, RecordTables, SessionRecords},
    task_domain::text,
    worktree_sync,
};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use super::super::{docs_memory_routes, task_shell::task_rule};
use super::{
    express, App, RequestCtx, Route, TaskSessionAllocation, TaskSessionBinding, TaskSessionRequest,
};
use crate::app::directory_list;
use crate::cli_bin::TerminalOptions;
use crate::terminal::{TerminalBackend, TerminalSize, TerminalSpec, TerminalStatus};
use crate::ws_chat_native::lifecycle as owner;

pub(super) async fn handle(
    app: &Arc<App>,
    route: Route,
    ctx: &RequestCtx,
    id: &str,
    body: &Value,
    query: &Value,
) -> Option<Response<Body>> {
    if docs_memory_routes::owns_session(route) {
        return Some(docs_memory_routes::handle_session(app, route, ctx, id, body).await);
    }
    let force = query["force"] == "1" || body["force"] == true;
    let result = match route {
        Route::DirectorySessionCreatePost => create(app, id, body).await,
        Route::SessionPatch => patch(app, id, body, false).await,
        Route::SessionDelete => delete(app, id, force, DeleteScope::Public).await,
        Route::RelocatePost => relocate(app, id, body, force).await,
        Route::VendorLoginPost => vendor_terminal(app, id).await,
        Route::RestartPost => super::restart_managed_terminal(app, id).await,
        Route::RestartSpawnPost => owner::restart_chat(app, id).await.map_err(|error| {
            if error.starts_with("restart-spawn only") {
                fail(400, &error)
            } else {
                error
            }
        }),
        Route::LivenessGet => liveness(app, id).await,
        Route::NoteCreatePost | Route::NotesListGet => notes(app, id, route, body).await,
        Route::ForkPost => fork(app, id, body).await,
        Route::RoleWorkersPut => Err(refusal(
            410,
            json!({
                "ok": false,
                "code": "role_sessions_retired",
                "error": "Roles are task attachments. Create a task, then attach its roles.",
                "url": "/air",
            }),
        )),
        Route::BundleExportGet => export_bundle(app, id, query).await,
        Route::ImportPost => import_bundle(app, body).await,
        _ => return None,
    };
    let (status, value) = error_to_response(route, result);
    Some(express::json(ctx, status, &value, &[]))
}

pub(super) fn error_to_response(route: Route, result: Result<Value, String>) -> (u16, Value) {
    match result {
        Ok(value) => (200, value),
        Err(error) => {
            let raw = error.strip_prefix("HTTP:").and_then(|e| e.split_once(':'));
            match raw.and_then(|(status, body)| {
                Some((
                    status.parse::<u16>().ok()?,
                    serde_json::from_str(body).ok()?,
                ))
            }) {
                Some(response) => response,
                None if is_not_found(&error) => (404, json!({"error":error})),
                None if error == "session is still active" => (409, json!({"error":error})),
                None if error.starts_with("SESSION_REVISION_CONFLICT")
                    || error.starts_with("STATE_WRITE_CONFLICT") =>
                {
                    (409, json!({"error":"session state changed concurrently"}))
                }
                None => {
                    eprintln!("[multicc-gateway] session operation {route:?} failed: {error}");
                    (500, json!({"error":"session operation failed"}))
                }
            }
        }
    }
}

pub(super) fn fail(status: u16, message: &str) -> String {
    refusal(status, json!({"error":message}))
}

fn refusal(status: u16, body: Value) -> String {
    format!("HTTP:{status}:{body}")
}

fn is_not_found(error: &str) -> bool {
    matches!(
        error,
        "session not found" | "Session not found" | "directory not found"
    )
}

async fn blocking<T: Send + 'static>(
    operation: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(operation)
        .await
        .map_err(|e| e.to_string())?
}

fn checkout(dir: &Value, id: &str) -> Result<(PathBuf, PathBuf, String, String), String> {
    owner::check_id(id)?;
    let path = dir["path"].as_str().ok_or("directory path missing")?;
    let repo = Path::new(path)
        .canonicalize()
        .map_err(|_| fail(400, "directory path missing on disk"))?;
    let path = repo.join(WORKTREE_SUBDIR).join(id);
    let branch = format!("multicc/{id}");
    let base = dir["baseBranch"]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| fail(400, "directory base branch missing"))?;
    Ok((repo, path, branch, format!("refs/heads/{base}")))
}

fn trimmed(body: &Value, key: &str) -> Result<Value, String> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(Value::Null),
        Some(Value::String(text)) => {
            let text = js::js_trim(text);
            Ok(if text.is_empty() {
                Value::Null
            } else {
                json!(text)
            })
        }
        _ => Err(fail(400, &format!("invalid {key}"))),
    }
}

fn provider_rows(root: &Path) -> Result<Vec<Value>, String> {
    let providers =
        multicc_core::provider_store::read(&root.join("providers.json"))?.unwrap_or_default();
    if let Some(rows) = providers
        .as_array()
        .or_else(|| providers["providers"].as_array())
    {
        return Ok(rows.clone());
    }
    Ok(Vec::new())
}

fn provider_exists(root: &Path, home: &Path, raw_cli: &str, id: &str) -> Result<bool, String> {
    let cli = create_rules::provider_family(raw_cli);
    // Named Claude/Codex accounts are resolved from the same official-accounts directory as the picker.
    for kind in ["claude", "codex"] {
        if id != format!("{kind}-official")
            && provider_catalog::is_official_provider_id(kind, Some(&json!(id)))
        {
            if cli != kind {
                return Ok(false);
            }
            return provider_catalog::lookup(root, home, cli, id)
                .map(|account| account.is_some())
                .map_err(|_| "provider lookup failed".into());
        }
    }
    if multicc_core::provider_registry::NativeProviderLine::parse(id)
        .is_some_and(|line| line.cli() == cli)
    {
        return Ok(true);
    }
    let rows = provider_rows(root)?;
    Ok(
        (matches!(cli, "claude" | "codex") && id == format!("{cli}-official"))
            || id == format!("{cli}-native:default")
            || (create_rules::is_vendor_native_line(id)
                && id.starts_with(&format!("{cli}-native:")))
            || rows.iter().any(|row| {
                if row["id"] != id {
                    return false;
                }
                if row["appType"] == cli
                    || row["appType"].is_null()
                    || row["compatibleClis"]
                        .as_array()
                        .is_some_and(|clis| clis.iter().any(|c| c == raw_cli || c == cli))
                {
                    return true;
                }
                let Ok(summary) = multicc_core::provider_catalog_snapshot::summarize(home, row)
                else {
                    return false;
                };
                let facts = multicc_core::provider_registry::ProviderCliFacts {
                    app_type: row["appType"].as_str().map(str::to_owned),
                    virtual_truthy: row["virtual"].is_object() || summary["isVirtual"] == true,
                    api_format: summary["apiFormat"]
                        .as_str()
                        .filter(|s| !s.trim().is_empty())
                        .map(str::to_owned),
                    protocol: summary["protocol"]
                        .as_str()
                        .filter(|s| !s.trim().is_empty())
                        .map(str::to_owned),
                    base_url_truthy: summary["baseUrl"]
                        .as_str()
                        .is_some_and(|s| !s.trim().is_empty()),
                    has_token_truthy: summary["hasToken"] == true,
                };
                multicc_core::provider_registry::provider_supports_cli(Some(&facts), Some(cli))
                    || multicc_core::provider_registry::provider_supports_cli(
                        Some(&facts),
                        Some(raw_cli),
                    )
            }),
    )
}

fn apply_profile(root: &Path, home: &Path, record: &mut Value, body: &Value) -> Result<(), String> {
    let cli = record["cli"].as_str().unwrap_or("claude").to_owned();
    for key in ["claudeWorkflow", "preferSubtasks"] {
        if let Some(value) = body.get(key) {
            if !value.is_boolean() {
                return Err(fail(400, &format!("invalid {key}")));
            }
            record[key] = value.clone();
        }
    }
    for key in ["model", "agent", "rolePrompt"] {
        if body.get(key).is_none() {
            continue;
        }
        let value = trimmed(body, key)?;
        if let Some(value) = value.as_str() {
            match key {
                "model" if !create_rules::valid_model(value) => {
                    return Err(fail(400, "invalid model"))
                }
                "agent"
                    if !matches!(
                        cli_capability::name_of(&cli).as_str(),
                        "claude" | "opencode"
                    ) || value.len() > 100
                        || !value
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b)) =>
                {
                    return Err(fail(
                        400,
                        "agent is only supported by Claude/OpenCode and must be a valid agent name",
                    ))
                }
                "rolePrompt" if value.encode_utf16().count() > 40_000 => {
                    return Err(fail(400, "rolePrompt too long (max 40000)"))
                }
                _ => {}
            }
        }
        record[key] = value;
    }
    if body.get("effort").is_some() {
        let mut effort = trimmed(body, "effort")?;
        let model = record["model"].as_str().unwrap_or_default();
        let legacy_ultracode = effort == "ultracode" && cli_capability::name_of(&cli) == "claude";
        if legacy_ultracode {
            effort = json!(cli_capability::legacy_claude_effort(model));
        }
        if let Some(level) = effort.as_str() {
            if !cli_capability::supports_effort(&cli, model, level) {
                return Err(fail(400, "invalid reasoning level"));
            }
        }
        if legacy_ultracode && body.get("claudeWorkflow").is_none() {
            record["claudeWorkflow"] = json!(true);
        }
        record["effort"] = effort;
    }
    if body.get("provider").is_some() {
        let mut provider = trimmed(body, "provider")?;
        if let Some(id) = provider.as_str().filter(|id| *id != "_default_") {
            if !provider_exists(root, home, &cli, id)? {
                return Err(fail(400, "invalid provider"));
            }
        }
        if provider == "_default_" {
            provider = Value::Null;
        }
        if provider != record["provider"] {
            record
                .as_object_mut()
                .expect("session")
                .remove("autoProviderLastRoute");
        }
        record["provider"] = provider;
        if body.get("providerSelection").is_none() {
            record["providerSelection"] = Value::Null;
        }
    }
    if let Some(value) = body.get("providerSelection") {
        let next = multicc_core::auto_provider_config::normalize_stored_provider_selection(
            &json!({"input":value,"facts":multicc_core::provider_misc::routing_facts()})
                .to_string(),
        )
        .and_then(|raw| serde_json::from_str::<Value>(&raw).map_err(|e| e.to_string()))?;
        if next.is_null() && !value.is_null() {
            return Err(fail(400, "invalid provider selection"));
        }
        if record["providerSelection"] != next {
            record
                .as_object_mut()
                .expect("session")
                .remove("autoProviderLastRoute");
        }
        record["providerSelection"] = next;
    }
    if let Some(subagent) = body.get("subagent") {
        if subagent.is_null() || subagent == false {
            record["subagent"] = Value::Null;
        } else {
            let family = create_rules::provider_family(&cli);
            if !matches!(family, "claude" | "codex") {
                return Err(fail(
                    400,
                    multicc_core::session_subagent::ERR_UNSUPPORTED_CLI,
                ));
            }
            let id = subagent["providerId"]
                .as_str()
                .filter(|p| !p.is_empty())
                .ok_or_else(|| fail(400, multicc_core::session_subagent::ERR_INVALID_PROVIDER))?;
            if !provider_exists(root, home, &cli, id)? {
                return Err(fail(
                    400,
                    multicc_core::session_subagent::ERR_INVALID_PROVIDER,
                ));
            }
            let model = subagent["model"]
                .as_str()
                .filter(|m| create_rules::valid_model(m))
                .ok_or_else(|| fail(400, multicc_core::session_subagent::ERR_MODEL_REQUIRED))?;
            let same_route =
                record["subagent"]["providerId"] == id && record["subagent"]["model"] == model;
            let prev_inherited = record["subagent"]["inherited"] == true
                || record["subagent"]["source"] == "inherited";
            let inherited = multicc_core::session_subagent::should_mark_inherited(
                same_route,
                prev_inherited,
                body["subagentInherited"] == true,
            );
            record["subagent"] = if inherited {
                json!({"providerId":id,"model":model,"inherited":true,"source":"inherited"})
            } else {
                json!({"providerId":id,"model":model,"source":"explicit"})
            };
        }
    }
    Ok(())
}

fn apply_preferences(home: &Path, record: &mut Value, body: &Value) -> Result<(), String> {
    if body.get("label").is_some() {
        let label = trimmed(body, "label")?;
        if label
            .as_str()
            .is_some_and(|v| v.encode_utf16().count() > 80)
        {
            return Err(fail(400, "label too long (max 80)"));
        }
        record["label"] = label;
    }
    if body.get("autoContinue").is_some() {
        record["autoContinue"] = json!(true);
    }
    if let Some(value) = body.get("autoCommit") {
        record["autoCommit"] = json!(js::serde::truthy(value));
    }
    if let Some(value) = body.get("memory") {
        if !(value.is_null() || value.is_array()) {
            return Err(fail(400, "invalid memory"));
        }
        record["memory"] = value.clone();
    }
    if let Some(value) = body.get("cliAccounts") {
        let mut existing = record["cliAccounts"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        if value.is_null() {
            existing.clear();
        } else {
            for (cli, account) in value
                .as_object()
                .ok_or_else(|| fail(400, "invalid cliAccounts"))?
            {
                if account.is_null() || account == "" {
                    existing.remove(cli);
                    continue;
                }
                let id = account
                    .as_str()
                    .ok_or_else(|| fail(400, "invalid CLI account"))?;
                let known = match cli.as_str() {
                    "agy" => multicc_core::agy_accounts::has_account(home, id),
                    "codebuddy" => multicc_core::codebuddy_accounts::has_account(home, id),
                    "commandcode" | "opencode" => {
                        multicc_core::account_subscription::valid_account(id)
                            && multicc_core::account_subscription::official_root(home)
                                .join("cli-keys")
                                .join(cli)
                                .join(format!("{id}.json"))
                                .is_file()
                    }
                    _ => false,
                };
                if !known {
                    return Err(fail(400, "invalid CLI account"));
                }
                existing.insert(cli.clone(), account.clone());
            }
        }
        if (record["cli"] == "agy" && record["cliAccounts"]["agy"] != json!(existing.get("agy")))
            || (record["cli"] == "codebuddy"
                && record["cliAccounts"]["codebuddy"] != json!(existing.get("codebuddy")))
        {
            record["cliSessionId"] = Value::Null;
            record
                .as_object_mut()
                .expect("session")
                .remove("_streamSessionId");
        }
        if existing.is_empty() {
            record
                .as_object_mut()
                .expect("session")
                .remove("cliAccounts");
        } else {
            record["cliAccounts"] = Value::Object(existing);
        }
    }
    Ok(())
}

async fn patch(app: &App, id: &str, body: &Value, require_idle: bool) -> Result<Value, String> {
    if body.get("cli").is_some() {
        return Err(fail(
            400,
            "cli cannot be changed with PATCH; use POST /api/sessions/:id/switch-cli",
        ));
    }
    let (root, home, request) = (app.data_root.clone(), app.home_dir.clone(), body.clone());
    let route_mutation = CONFIG_FIELDS.iter().any(|key| body.get(*key).is_some());
    let record = owner::change_record(app, id, move |record, busy| {
        if matches!(record["type"].as_str(), Some("aux" | "gateway")) {
            return Err(fail(400, "system session cannot be renamed"));
        }
        if require_idle && (busy || !record["pendingConfiguration"].is_null()) {
            return Err(fail(409, "session configuration is active or pending"));
        }
        let prev_cli_accounts = record["cliAccounts"].clone();
        apply_preferences(&home, record, &request)?;
        let cli_accounts_changed = record["cliAccounts"] != prev_cli_accounts;
        if route_mutation {
            let mut draft = record.clone();
            let pending = &record["pendingConfiguration"];
            if let Some(pending_cli) = pending["cli"].as_str().filter(|s| !s.is_empty()) {
                draft["cli"] = json!(pending_cli);
            }
            if let Some(profile) = pending["profile"].as_object() {
                draft
                    .as_object_mut()
                    .expect("session")
                    .extend(profile.clone());
            }
            apply_profile(&root, &home, &mut draft, &request)?;
            if busy || !pending.is_null() {
                let profile = CONFIG_FIELDS
                    .into_iter()
                    .map(|key| (key.to_owned(), draft[key].clone()))
                    .collect::<Map<String, Value>>();
                let mut next_pending = json!({"cli":draft["cli"],"profile":profile,
                    "fresh":pending["fresh"] == true, "updatedAt":iso_timestamp_now()});
                if let Some(source) = pending.get("source").filter(|v| !v.is_null()) {
                    next_pending["source"] = source.clone();
                }
                record["pendingConfiguration"] = next_pending;
            } else {
                let config_changed = draft != *record;
                *record = draft;
                if config_changed {
                    if let Some(ts) = record["taskState"].as_object_mut() {
                        ts.insert("apiError".into(), Value::Null);
                        if ts.get("runState").and_then(Value::as_str) == Some("error") {
                            ts.insert("runState".into(), json!("idle"));
                        }
                        if ts.get("classifyState").and_then(Value::as_str) == Some("E") {
                            ts.insert("classifyState".into(), Value::Null);
                        }
                    }
                }
                if record["kind"] == "chat" {
                    let cli = text(&record["cli"]).to_owned();
                    if !cli.is_empty() {
                        if let Ok(active) = cli_switch::active_state(
                            record,
                            &json!(super::super::now_ms()),
                            cli_capability::is_providerless(&cli),
                            &[],
                        ) {
                            record["cliStates"][&cli] = active;
                        }
                    }
                }
            }
        } else if cli_accounts_changed && !busy {
            if let Some(ts) = record["taskState"].as_object_mut() {
                ts.insert("apiError".into(), Value::Null);
                if ts.get("runState").and_then(Value::as_str) == Some("error") {
                    ts.insert("runState".into(), json!("idle"));
                }
                if ts.get("classifyState").and_then(Value::as_str) == Some("E") {
                    ts.insert("classifyState".into(), Value::Null);
                }
            }
        }
        Ok(())
    })
    .await?;
    let mut result = record.clone();
    result
        .as_object_mut()
        .ok_or("invalid session record")?
        .remove("creationRequestHash");
    if route_mutation && !record["pendingConfiguration"].is_null() {
        if let Some(draft) = record["pendingConfiguration"]["profile"].as_object() {
            result
                .as_object_mut()
                .expect("session")
                .extend(draft.clone());
        }
        result["deferred"] = json!(true);
        result["appliesOn"] = json!("next_turn");
    }
    result["effectiveModel"] = record["model"].clone();
    result["effectiveEffort"] = record["effort"].clone();
    Ok(result)
}

pub(super) async fn patch_provider_session(
    app: &App,
    id: &str,
    row: &Value,
    body: &Value,
    dry_run: bool,
    require_idle: bool,
) -> Result<Value, String> {
    if !dry_run {
        return patch(app, id, body, require_idle).await;
    }
    let mut draft = row.clone();
    let pending = &row["pendingConfiguration"];
    if let Some(pending_cli) = pending["cli"].as_str().filter(|s| !s.is_empty()) {
        draft["cli"] = json!(pending_cli);
    }
    if let Some(profile) = pending["profile"].as_object() {
        if let Some(map) = draft.as_object_mut() {
            map.extend(profile.clone());
        }
    }
    let (root, home) = (app.data_root.clone(), app.home_dir.clone());
    let request = body.clone();
    let mut preview = tokio::task::spawn_blocking(move || {
        apply_profile(&root, &home, &mut draft, &request)?;
        Ok::<Value, String>(draft)
    })
    .await
    .map_err(|error| error.to_string())??;
    let busy = owner::live(app, id).await["busy"] == true;
    if busy || !pending.is_null() {
        preview["deferred"] = json!(true);
        preview["appliesOn"] = json!("next_turn");
    }
    Ok(preview)
}

async fn create(app: &App, dir_id: &str, body: &Value) -> Result<Value, String> {
    let cli = trimmed(body, "cli")?;
    let kind = trimmed(body, "kind")?;
    let mode = trimmed(body, "experimentalMode")?;
    let task = kind == "chat" && mode.is_null();
    let label = trimmed(body, "label")?;
    let mut input = Value::Object(
        [
            "model",
            "effort",
            "provider",
            "providerSelection",
            "claudeWorkflow",
            "preferSubtasks",
            "agent",
            "rolePrompt",
            "subagent",
            "cliAccounts",
            "clientMsgId",
        ]
        .into_iter()
        .filter_map(|key| body.get(key).map(|value| (key.to_owned(), value.clone())))
        .collect(),
    );
    input["cli"] = if task && cli.is_null() {
        json!("claude")
    } else {
        cli
    };
    input["kind"] = kind;
    input["label"] = if task && label.is_null() {
        json!("新任务")
    } else {
        label
    };
    input["experimentalMode"] = mode;
    let (mut record, directory) = create_record(app, dir_id, input, task, None).await?;
    if task {
        let id = text(&record["id"]).to_owned();
        let task = owner::adopt_first_task(app, &id, directory).await?;
        let task_id = task["id"].as_str().ok_or("missing task id")?;
        let task_dir = task["dirId"].as_str().ok_or("missing task directory")?;
        change_task_binding(
            app,
            TaskSessionBinding {
                task_id,
                session_id: &id,
                dir_id: task_dir,
            },
            true,
        )
        .await?;
        record["taskBoundTaskId"] = task["id"].clone();
        record["taskId"] = task["id"].clone();
        record["url"] = json!(format!("/?id={id}"));
    }
    record
        .as_object_mut()
        .ok_or("invalid session record")?
        .remove("creationRequestHash");
    Ok(record)
}

fn hash(input: &Value) -> String {
    format!("{:x}", Sha256::digest(input.to_string().as_bytes()))
}

struct ForkSeed {
    history: Vec<V>,
    memory_from: Option<PathBuf>,
}

fn memory_root(app: &App) -> PathBuf {
    std::env::var_os("MULTICC_MEMORY_ROOT")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| app.package_root.join("memories"))
}

fn copy_memory_files(from: &Path, to: &Path) -> std::io::Result<()> {
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        let metadata = entry.file_type()?;
        if metadata.is_file() {
            std::fs::copy(entry.path(), to.join(name))?;
        } else if metadata.is_dir() {
            let child = to.join(name);
            std::fs::create_dir(&child)?;
            copy_memory_files(&entry.path(), &child)?;
        }
    }
    Ok(())
}

fn initialize_configuration(
    root: &Path,
    home: &Path,
    record: &mut Value,
    input: &Value,
) -> Result<(), String> {
    apply_profile(root, home, record, input)?;
    apply_preferences(home, record, input)?;
    record["autoCommit"] = json!(create_rules::auto_commit(input["autoCommit"] == false));
    crate::ws_chat_native::session_list::normalize_provider(record);
    if record["kind"] == "chat" {
        let cli = text(&record["cli"]).to_owned();
        record["cliStates"][&cli] = cli_switch::active_state(
            record,
            &json!(super::super::now_ms()),
            cli_capability::is_providerless(&cli),
            &[],
        )?;
    }
    Ok(())
}

async fn create_record(
    app: &App,
    dir_id: &str,
    input: Value,
    planned: bool,
    fork: Option<ForkSeed>,
) -> Result<(Value, Value), String> {
    let (root, home, dir_id) = (
        app.data_root.clone(),
        app.home_dir.clone(),
        dir_id.to_owned(),
    );
    let directory = owner::read_directory(app, &dir_id).await?;
    if directory.is_null() {
        return Err("directory not found".into());
    }
    let memory = memory_root(app);
    owner::write_records(app, move |records| {
        let cli = text(&input["cli"]);
        let kind = text(&input["kind"]);
        if !cli_switch::SUPPORTED_CHAT_CLIS.contains(&cli) {
            return Err(fail(400, &format!("cli must be {}", cli_switch::SUPPORTED_CHAT_CLIS.join(", "))));
        }
        if !matches!(kind, "chat" | "terminal") {
            return Err(fail(400, "kind must be terminal or chat"));
        }
        if kind == "terminal" && create_rules::chat_only_cli(cli) {
            return Err(fail(400, &format!("{cli} only supports chat sessions")));
        }
        // A retired alias (`codex-exp`, `claude-exp`) is accepted as input but a
        // record only ever stores the live lane id.
        let live_cli = cli_capability::name_of(cli);
        let cli = live_cli.as_str();
        if !input["experimentalMode"].is_null() {
            return Err(fail(400, "experimental session mode requires the native terminal-mirror owner"));
        }
        let name = directory["name"].as_str().filter(|name| !name.is_empty())
            .or_else(|| Path::new(text(&directory["path"])).file_name().and_then(|name| name.to_str()))
            .unwrap_or_default();
        let stem = create_rules::session_id_stem(name, cli, kind == "chat");
        let request_id = planned.then(|| input["clientMsgId"].as_str())
            .flatten().filter(|client| !client.is_empty())
            .map(|client| hash(&json!([dir_id, client])));
        let fingerprint = request_id.as_ref().map(|_| hash(&input));
        let (id, existing) = match request_id.as_ref() {
            Some(request) => {
                let id = format!("task-{}", &request[..32]);
                let key = JsString::from(id.as_str());
                let existing = records.read(|tables| tables.sessions.get(&key).map(js::to_serde))?;
                (id, existing)
            }
            None => {
                let id = records.read(|tables| {
                    let max = tables.sessions.values()
                        .filter(|row| row.get("dirId") == Some(&V::from(dir_id.as_str())))
                        .map(|row| {
                            let id = row.get("id").map(js::js_to_string).unwrap_or_default();
                            create_rules::session_id_sequence(&id.to_string_lossy(), &stem)
                        })
                        .max().unwrap_or(0);
                    create_rules::numbered_ids(&stem, max).find(|id| {
                        tables.sessions.get(&JsString::from(id.as_str())).is_none()
                            && !directory_cleanup_reserves_id(tables, id)
                    })
                })?;
                (match id {
                    Some(id) => id,
                    None => create_rules::random_session_id(&stem).map_err(|e| e.to_string())?,
                }, None)
            }
        };
        if let Some(existing) = existing {
            if existing["creationRequestHash"].as_str() != fingerprint.as_deref() {
                return Err(fail(409, "clientMsgId was already used with different session settings"));
            }
            return Ok((existing, directory));
        }
        let key = JsString::from(id.as_str());
        if records.read(|tables| directory_cleanup_reserves_id(tables, &id))? {
            return Err(fail(409, "session resource cleanup is still pending"));
        }
        let (repo, path, branch, base) = checkout(&directory, &id)?;
        let created = iso_timestamp_now();
        let mut record = json!({"id":id,"dirId":dir_id,"cli":cli,"kind":kind,
            "cliSessionId":null,"label":null,"model":null,"provider":null,"providerSelection":null,
            "effort":null,"agent":null,"streaming":kind=="chat" && cli_capability::is_resident(cli),
            "autoContinue":true,"autoCommit":true,"workspaceState":if planned { "planned" } else { "awake" },
            "workspaceOwnerSessionId":null,"workspaceBaseCommit":null,"createdAt":created,"lastWorkAt":created,
            "worktreePath":path,"branch":branch});
        initialize_configuration(&root, &home, &mut record, &input)?;
        if let Some(fingerprint) = fingerprint {
            record["creationRequestHash"] = json!(fingerprint);
        }
        if let Some(handoff) = input.get("pendingCliHandoff") {
            record["pendingCliHandoff"] = handoff.clone();
        }
        let created_checkout = !planned && !path.try_exists().map_err(|e| e.to_string())?;
        let branch_ref = format!("refs/heads/{branch}");
        let existing_branch = !planned && git(&repo, &["show-ref", "--verify", "--quiet", &branch_ref]).is_ok();
        if !planned {
            if !created_checkout || existing_branch {
                return Err(fail(409, "session workspace already exists"));
            }
            worktree_sync::materialize_planned(&repo, &path, &branch, &base)?;
        }
        let history_root = root.join("chat_history");
        let transcript = chat_history_file::transcript_path(&history_root, &id);
        let mut copied = None;
        if let Some(fork) = fork {
            let (encoded, _) = chat_history_file::encode_rows(&fork.history);
            let prepared = (|| {
                multicc_core::state_file::write_bytes_atomic(&transcript, &encoded, 0o600, 0o700)?;
                if let Some(source) = fork.memory_from {
                    let metadata = match std::fs::symlink_metadata(&source) {
                        Ok(metadata) => metadata,
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                        Err(error) => return Err(error),
                    };
                    let anchor = memory.canonicalize()?;
                    let source = source.canonicalize()?;
                    let parent = memory.join(&dir_id).join("sessions");
                    if metadata.is_symlink() || !source.starts_with(&anchor)
                        || !parent.canonicalize()?.starts_with(&anchor) {
                        return Err(std::io::Error::other("invalid session memory path"));
                    }
                    let destination = parent.join(&id);
                    std::fs::create_dir(&destination)?;
                    copied = Some(destination.clone());
                    copy_memory_files(&source, &destination)?;
                }
                Ok::<_, std::io::Error>(())
            })();
            if let Err(error) = prepared {
                if let Some(path) = copied {
                    let _ = std::fs::remove_dir_all(path);
                }
                let _ = std::fs::remove_file(&transcript);
                if created_checkout {
                    let _ = remove_checkout(&repo, &path, &branch, true);
                }
                return Err(error.to_string());
            }
        }
        let saved = owner::transact_session(records, "http.create-session", &id, |tables| {
            let current = tables.directories.get(&JsString::from(dir_id.as_str())).map(js::to_serde);
            if current.as_ref() != Some(&directory)
                || tables.sessions.get(&key).is_some()
                || directory_cleanup_reserves_id(tables, &id)
            {
                return Err("SESSION_REVISION_CONFLICT".into());
            }
            tables.sessions.insert(js::from_serde(&record))?;
            Ok(())
        });
        if let Err(error) = saved {
            let can_undo = !error.starts_with("SESSION_COMMIT_UNCERTAIN")
                && records
                    .read(|tables| tables.sessions.get(&key).is_none())
                    .unwrap_or(false);
            if can_undo {
                if created_checkout {
                    let _ = remove_checkout(&repo, &path, &branch, true);
                }
                let _ = std::fs::remove_file(&transcript);
                if let Some(path) = copied {
                    let _ = std::fs::remove_dir_all(path);
                }
            }
            return Err(error);
        }
        Ok((record, directory))
    }).await
}

fn git(repo: &Path, args: &[&str]) -> Result<String, String> {
    git_with_index(repo, args, None)
}

fn git_raw(repo: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let out = Command::new("git")
        .current_dir(repo)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(out.stdout)
}

fn git_with_index(repo: &Path, args: &[&str], index: Option<&OsStr>) -> Result<String, String> {
    let mut command = Command::new("git");
    command
        .current_dir(repo)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null());
    if let Some(index) = index {
        command.env("GIT_INDEX_FILE", index);
    }
    let out = command.output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn backup_worktree(repo: &Path, path: &Path, branch: &str) -> Result<Option<Value>, String> {
    let branch_ref = format!("refs/heads/{branch}");
    let Ok(head) = git(repo, &["rev-parse", "--verify", &branch_ref]) else {
        if path.exists() {
            return Err("cannot back up a worktree with no branch".into());
        }
        return Ok(None);
    };
    let nonce = random_id::random_uuid_v4().map_err(|error| error.to_string())?;
    let reference = format!("refs/multicc/session-backups/{branch}/{nonce}");
    let mut commit = head.clone();
    if path.exists() && !git(path, &["status", "--porcelain"])?.is_empty() {
        let mut common = PathBuf::from(git(repo, &["rev-parse", "--git-common-dir"])?);
        if !common.is_absolute() {
            common = repo.join(common);
        }
        let index = common.join(format!("multicc-session-backup-{nonce}.index"));
        let result = (|| {
            let staged_tree = git(path, &["write-tree"])?;
            let original_tree = git(path, &["rev-parse", "HEAD^{tree}"])?;
            let staged = if staged_tree == original_tree {
                head.clone()
            } else {
                git(
                    path,
                    &[
                        "commit-tree",
                        &staged_tree,
                        "-p",
                        &head,
                        "-m",
                        "MultiCC session staged backup",
                    ],
                )?
            };
            let index = Some(index.as_os_str());
            git_with_index(path, &["read-tree", &staged], index)?;
            git_with_index(path, &["add", "-A", "--", "."], index)?;
            let tree = git_with_index(path, &["write-tree"], index)?;
            if tree == staged_tree {
                return Ok(staged);
            }
            git(
                path,
                &[
                    "commit-tree",
                    &tree,
                    "-p",
                    &staged,
                    "-m",
                    "MultiCC session worktree backup",
                ],
            )
        })();
        let _ = std::fs::remove_file(&index);
        commit = result?;
    }
    git(repo, &["update-ref", &reference, &commit])?;
    Ok(Some(json!({"ref":reference,"commit":commit})))
}

fn remove_checkout(repo: &Path, path: &Path, branch: &str, force: bool) -> Result<(), String> {
    if path.try_exists().map_err(|e| e.to_string())? {
        let path = path.to_str().ok_or("invalid worktree path")?;
        let mut args = vec!["worktree", "remove"];
        if force {
            args.push("--force");
        }
        args.extend(["--", path]);
        git(repo, &args)?;
    }
    let branch_ref = format!("refs/heads/{branch}");
    if git(repo, &["show-ref", "--verify", "--quiet", &branch_ref]).is_ok() {
        git(
            repo,
            &["branch", if force { "-D" } else { "-d" }, "--", branch],
        )?;
    }
    Ok(())
}

fn worktree_disposal(
    dir: &Value,
    record: &Value,
    rows: &[V],
    force: bool,
) -> Result<Option<(PathBuf, PathBuf, String)>, String> {
    worktree_disposal_with_carry(dir, record, rows, force, false)
}

fn worktree_disposal_with_carry(
    dir: &Value,
    record: &Value,
    rows: &[V],
    force: bool,
    allow_dirty: bool,
) -> Result<Option<(PathBuf, PathBuf, String)>, String> {
    if rows
        .iter()
        .any(|row| js::to_serde(row)["workspaceOwnerSessionId"] == record["id"])
        || record["retiredWorktrees"]
            .as_array()
            .is_some_and(|v| !v.is_empty())
    {
        return Err(refusal(
            409,
            json!({"ok":false,"blocked":true,"code":"shell_workspace_referenced",
            "reasons":["shell_workspace_referenced"]}),
        ));
    }
    if dir.is_null() {
        return Err("directory not found".into());
    }
    if record["worktreePath"].is_null() || js::serde::truthy(&record["workspaceOwnerSessionId"]) {
        return Ok(None);
    }
    let (repo, path, branch, base) = checkout(dir, text(&record["id"]))?;
    let stored_path = Path::new(text(&record["worktreePath"]));
    if (stored_path != path
        && stored_path
            != Path::new(text(&dir["path"]))
                .join(WORKTREE_SUBDIR)
                .join(text(&record["id"])))
        || record["branch"] != branch
    {
        return Err(fail(409, "workspace_identity_conflict"));
    }
    let branch_ref = format!("refs/heads/{branch}");
    if path.exists() {
        let git_common = |cwd: &Path| -> Result<PathBuf, String> {
            let git_dir = git(cwd, &["rev-parse", "--git-common-dir"])?;
            cwd.join(git_dir)
                .canonicalize()
                .map_err(|error| error.to_string())
        };
        if path.canonicalize().ok().as_deref() != Some(path.as_path())
            || git(&path, &["symbolic-ref", "--quiet", "HEAD"]).as_deref()
                != Ok(branch_ref.as_str())
            || git_common(&path)? != git_common(&repo)?
        {
            return Err(fail(409, "workspace_identity_conflict"));
        }
        if !force && !allow_dirty && !git(&path, &["status", "--porcelain"])?.is_empty() {
            return Err(refusal(
                409,
                json!({"ok":false,"blocked":true,"reasons":["dirty"]}),
            ));
        }
    }
    if !force
        && git(&repo, &["show-ref", "--verify", "--quiet", &branch_ref]).is_ok()
        && git(&repo, &["merge-base", "--is-ancestor", &branch_ref, &base]).is_err()
    {
        return Err(refusal(
            409,
            json!({"ok":false,"blocked":true,"reasons":["unmerged"]}),
        ));
    }
    Ok(Some((repo, path, branch)))
}

async fn check_history_deletion(app: &App, id: &str) -> Result<(), String> {
    use multicc_core::task_history_retention::{
        self as policy, MessageSummary, RefusalTaskInput, TaskRefSummary, TaskSummary,
    };

    let rows = owner::read_history(app, id).await?;
    let root = app.data_root.clone();
    let id = id.to_owned();
    blocking(move || {
        let board = multicc_core::task_domain::repository::read_board_snapshot(&root.join("task_board.json"))?;
        let opt = |value: &Value| value.as_str().map(str::to_owned);
        let tasks: Vec<_> = board["tasks"].as_object().into_iter().flat_map(|map| map.values())
            .map(|task| TaskSummary {
                id: text(&task["id"]).to_owned(),
                title: opt(&task["title"]),
                deleting: js::serde::truthy(&task["deleting"]),
                chat_session_id: opt(&task["chatSessionId"]),
                worker_session_id: opt(&task["routing"]["workerSessionId"]),
                refs: task["refs"].as_array().into_iter().flatten().map(|row| TaskRefSummary {
                    session_id: opt(&row["sessionId"]),
                    user_msg_id: opt(&row["userMsgId"]),
                    assistant_msg_id: opt(&row["assistantMsgId"]),
                }).collect(),
            }).collect();
        let messages: Vec<_> = rows.iter().map(|row| MessageSummary {
            id: row.get("id").and_then(|v| opt(&js::to_serde(v))),
            task_id: row.get("taskId").and_then(|v| opt(&js::to_serde(v))),
        }).collect();
        let references = policy::collect_references(&id, &tasks, &messages);
        if references.is_empty() {
            return Ok(());
        }
        let inputs: Vec<_> = references.iter().map(|entry| RefusalTaskInput {
            id: Some(entry.id.clone()), title: Some(entry.title.clone()), via: Some(entry.via.into()),
        }).collect();
        Err(refusal(409, json!({"ok":false,"blocked":true,"code":"TASK_HISTORY_REFERENCED",
            "reasons":[policy::REFUSAL_REASON],
            "tasks":references.iter().map(|entry| json!({"id":entry.id,"title":entry.title,"via":entry.via})).collect::<Vec<_>>(),
            "taskIds":references.iter().map(|entry| &entry.id).collect::<Vec<_>>(),
            "error":policy::format_refusal_message(&inputs)})))
    }).await
}

struct TaskIdentity {
    task_id: String,
    session_id: String,
    dir_id: String,
}

impl TaskIdentity {
    fn checked(binding: TaskSessionBinding<'_>) -> Result<Self, String> {
        let task_id = binding.task_id;
        if task_id.is_empty()
            || task_id.len() > 160
            || !task_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_.:-".contains(&byte))
            || binding.session_id.len() > 160
            || owner::check_id(binding.session_id).is_err()
            || !multicc_core::session_git::valid_dir_id(binding.dir_id)
        {
            return Err(task_rule(
                "invalid_execution_identity",
                400,
                "Invalid task, session or directory ID",
                None,
            ));
        }
        Ok(Self {
            task_id: task_id.to_owned(),
            session_id: binding.session_id.to_owned(),
            dir_id: binding.dir_id.to_owned(),
        })
    }

    fn check_session(&self, record: &Value) -> Result<(), String> {
        if record["id"] != self.session_id
            || record["dirId"] != self.dir_id
            || record["kind"] != "chat"
            || record["taskExecutionSlot"] == true
            || js::serde::truthy(&record["experimentalMode"])
            || matches!(
                record["type"].as_str(),
                Some("aux" | "gateway" | "commander")
            )
        {
            return Err(self.conflict());
        }
        Ok(())
    }

    fn conflict(&self) -> String {
        task_rule(
            "execution_identity_conflict",
            409,
            "Session does not belong to the reserved task and directory",
            None,
        )
    }
}

#[allow(dead_code)]
// kept: not reachable from the Rust front door yet; wiring lands with the remaining no-node batches
pub(super) async fn allocate_task_session(
    app: &App,
    request: TaskSessionRequest<'_>,
) -> Result<TaskSessionAllocation, String> {
    let identity = TaskIdentity::checked(request.binding)?;
    if identity.session_id
        != format!(
            "task-{}",
            identity
                .task_id
                .strip_prefix("tsk_")
                .unwrap_or(&identity.task_id)
        )
    {
        return Err(identity.conflict());
    }
    let title = js::js_trim(request.title).to_owned();
    if title.is_empty() || title.encode_utf16().count() > 120 || !request.runtime.is_object() {
        return Err(task_rule(
            "invalid_configuration",
            400,
            "A title and runtime configuration are required",
            None,
        ));
    }
    if request.workspace_base_commit.is_some_and(|commit| {
        !matches!(commit.len(), 40 | 64) || !commit.bytes().all(|byte| byte.is_ascii_hexdigit())
    }) {
        return Err(task_rule(
            "invalid_configuration",
            400,
            "Invalid workspace base commit",
            None,
        ));
    }
    if request
        .workspace_owner_session_id
        .is_some_and(|id| owner::check_id(id).is_err() || id == identity.session_id)
    {
        return Err(task_rule(
            "invalid_execution_identity",
            400,
            "Invalid workspace owner session ID",
            None,
        ));
    }
    let workspace_owner = request.workspace_owner_session_id.map(str::to_owned);
    let base_commit = request.workspace_base_commit.map(str::to_owned);
    let assignee = request.assignee_employee_id.map(str::to_owned);
    let assignee_snapshot = request.assignee_snapshot.cloned();
    let root = app.data_root.clone();
    let home = app.home_dir.clone();
    let mut runtime = request.runtime.clone();
    runtime
        .as_object_mut()
        .ok_or("invalid task runtime")?
        .remove("label");
    owner::write_records(app, move |records| {
        owner::transact_session(records, "task-shell.allocate-session", &identity.session_id, |tables| {
            let dir = tables.directories.get(&JsString::from(identity.dir_id.as_str()))
                .map(js::to_serde).ok_or_else(|| task_rule("directory_missing", 404, "Task directory not found", None))?;
            let key = JsString::from(identity.session_id.as_str());
            if let Some(row) = tables.sessions.get(&key) {
                let record = js::to_serde(row);
                identity.check_session(&record)?;
                if record["taskBoundTaskId"] != identity.task_id
                    || record["workspaceOwnerSessionId"].as_str() != workspace_owner.as_deref()
                {
                    return Err(identity.conflict());
                }
                let baseline = task_workspace_baseline(&dir, &record)?;
                return Ok(TaskSessionAllocation { record, baseline, reused: true });
            }
            if directory_cleanup_reserves_id(tables, &identity.session_id) {
                return Err(task_rule("session_cleanup_pending", 409, "Session resource cleanup is still pending", None));
            }
            if tables.sessions.values().any(|row| row.get("taskBoundTaskId") == Some(&V::from(identity.task_id.as_str()))) {
                return Err(identity.conflict());
            }
            let cli = runtime["cli"].as_str().filter(|cli| !cli.is_empty()).unwrap_or("claude");
            if !cli_switch::SUPPORTED_CHAT_CLIS.contains(&cli) {
                return Err(task_rule("invalid_configuration", 400, "Unsupported CLI", None));
            }
            let live_cli = cli_capability::name_of(cli);
            let cli = live_cli.as_str();
            let (_, path, branch, _) = checkout(&dir, &identity.session_id)?;
            let shared = match workspace_owner.as_deref() {
                Some(owner_id) => {
                    let source = tables.sessions.get(&JsString::from(owner_id)).map(js::to_serde)
                        .ok_or_else(|| task_rule("shell_workspace_unavailable", 409, "Workspace owner session not found", None))?;
                    if source["dirId"] != identity.dir_id || source["kind"] != "chat"
                        || source["taskExecutionSlot"] == true || js::serde::truthy(&source["workspaceOwnerSessionId"])
                        || !matches!(source["workspaceState"].as_str(), None | Some("awake"))
                    {
                        return Err(task_rule("shell_workspace_unavailable", 409, "Shared workspace is unavailable", None));
                    }
                    let baseline = task_workspace_baseline(&dir, &source)?.ok_or_else(|| {
                        task_rule("shell_workspace_unavailable", 409, "Shared workspace is unavailable", None)
                    })?;
                    Some((source, baseline))
                }
                None => None,
            };
            let now = iso_timestamp_now();
            let mut record = json!({"id":identity.session_id,"dirId":identity.dir_id,"taskBoundTaskId":identity.task_id,
                "kind":"chat","cli":cli,"cliSessionId":null,"label":null,"model":null,"provider":null,"providerSelection":null,
                "effort":null,"agent":null,"streaming":cli_capability::is_resident(cli),"autoContinue":true,
                "createdAt":now,"lastWorkAt":now,"workspaceBaseCommit":base_commit,
                "workspaceOwnerSessionId":workspace_owner,"workspaceState":if shared.is_some() { "awake" } else { "planned" },
                "worktreePath":path,"branch":branch});
            let baseline = shared.map(|(source, baseline)| {
                record["worktreePath"] = source["worktreePath"].clone();
                record["branch"] = source["branch"].clone();
                baseline
            });
            if let Some(assignee) = &assignee {
                record["assigneeEmployeeId"] = json!(assignee);
                record["assigneeSnapshot"] = json!(assignee_snapshot);
            }
            initialize_configuration(&root, &home, &mut record, &runtime)?;
            record["label"] = json!(title);
            tables.sessions.insert(js::from_serde(&record))?;
            Ok(TaskSessionAllocation { record, baseline, reused: false })
        })
    })
    .await.map_err(task_session_error)
}

#[allow(dead_code)]
// kept: not reachable from the Rust front door yet; wiring lands with the remaining no-node batches
fn task_workspace_baseline(dir: &Value, record: &Value) -> Result<Option<Value>, String> {
    if !matches!(record["workspaceState"].as_str(), None | Some("awake")) {
        return Ok(None);
    }
    let unavailable = || {
        task_rule(
            "shell_workspace_unavailable",
            409,
            "Workspace checkout is unavailable",
            None,
        )
    };
    let path = record["worktreePath"]
        .as_str()
        .map(Path::new)
        .filter(|path| path.is_dir())
        .ok_or_else(unavailable)?;
    let branch = record["branch"]
        .as_str()
        .filter(|branch| !branch.is_empty())
        .ok_or_else(unavailable)?;
    let root = dir["path"]
        .as_str()
        .map(Path::new)
        .ok_or_else(unavailable)?;
    let common = |cwd: &Path| {
        git(cwd, &["rev-parse", "--git-common-dir"])
            .ok()
            .and_then(|path| cwd.join(path).canonicalize().ok())
    };
    let common_dir = common(root).ok_or_else(unavailable)?;
    let branch_ref = format!("refs/heads/{branch}");
    if common(path).as_ref() != Some(&common_dir)
        || git(path, &["symbolic-ref", "--quiet", "HEAD"])
            .ok()
            .as_deref()
            != Some(branch_ref.as_str())
    {
        return Err(unavailable());
    }
    let commit = git(path, &["rev-parse", "--verify", "HEAD"]).map_err(|_| unavailable())?;
    Ok(Some(
        json!({"commit":commit,"branch":branch,"baseBranch":dir["baseBranch"],"worktreePath":path}),
    ))
}

pub(super) async fn change_task_binding(
    app: &App,
    binding: TaskSessionBinding<'_>,
    attach: bool,
) -> Result<bool, String> {
    let identity = TaskIdentity::checked(binding)?;
    let session = identity.session_id.clone();
    let result = owner::change_task_link(app, &session, move |tables, row| {
        identity.check_session(row)?;
        let bound = row["taskBoundTaskId"].as_str().filter(|id| !id.is_empty());
        if bound.is_some_and(|id| id != identity.task_id) {
            return Err(identity.conflict());
        }
        if attach {
            if tables
                .directories
                .get(&JsString::from(identity.dir_id.as_str()))
                .is_none()
            {
                return Err(task_rule(
                    "directory_missing",
                    404,
                    "Task directory not found",
                    None,
                ));
            }
            if bound.is_some() {
                return Ok(false);
            }
            if tables.sessions.values().any(|record| {
                record.get("taskBoundTaskId") == Some(&V::from(identity.task_id.as_str()))
            }) {
                return Err(identity.conflict());
            }
            row["taskBoundTaskId"] = json!(identity.task_id);
            return Ok(true);
        }
        if bound.is_none() {
            return Ok(false);
        }
        if js::serde::truthy(&row["workspaceOwnerSessionId"]) || row["workspaceState"] == "planned"
        {
            return Err(task_rule(
                "task_execution_workspace_required",
                409,
                "Restore an independent workspace or destroy this execution session",
                None,
            ));
        }
        let fields = row.as_object_mut().ok_or("invalid session record")?;
        fields.remove("taskBoundTaskId");
        if fields
            .get("taskState")
            .is_some_and(|state| state["taskId"] == identity.task_id)
        {
            fields.insert(
                "taskState".into(),
                js::to_serde(&multicc_core::session_records::task_state_defaults()),
            );
        }
        Ok(true)
    })
    .await;
    match result {
        Err(error) if !attach && is_not_found(&error) => Ok(false),
        other => other.map_err(task_session_error),
    }
}

/// Complete the task owner's prepared deletion while the session is paused.
/// The task owner keeps its deletion barrier until this operation settles.
pub(crate) async fn destroy_task_session(
    app: &App,
    id: &str,
    pause: &owner::PausedSession,
    validate: impl FnOnce(&Value, &RecordTables) -> Result<(), String> + Send + 'static,
) -> Result<(), String> {
    let root = app.data_root.clone();
    let session = id.to_owned();
    owner::remove(
        app,
        id,
        pause,
        None,
        move |row, tables| validate(row, tables),
        move |(), _| async move {
            blocking(move || {
                cleanup_session_history(&root, &session)?;
                multicc_core::task_domain::message_search::remove(&root, &session)
            })
            .await
        },
    )
    .await
}

fn task_session_error(error: String) -> String {
    if error.starts_with("TASK_RULE:") {
        return error;
    }
    if is_not_found(&error) {
        return task_rule(
            if error == "directory not found" {
                "directory_missing"
            } else {
                "session_not_found"
            },
            404,
            &error,
            None,
        );
    }
    if error == "session is still active" {
        return task_rule("task_busy", 409, &error, None);
    }
    if error.starts_with("SESSION_COMMIT_UNCERTAIN") {
        return task_rule(
            "session_commit_uncertain",
            500,
            "Could not confirm the session commit",
            None,
        );
    }
    if error.starts_with("SESSION_REVISION_CONFLICT") || error.starts_with("STATE_WRITE_CONFLICT") {
        return task_rule(
            "session_revision_conflict",
            409,
            "Session changed concurrently",
            None,
        );
    }
    if let Some((status, body)) = error
        .strip_prefix("HTTP:")
        .and_then(|wire| wire.split_once(':'))
        .and_then(|(status, raw)| {
            Some((
                status.parse::<u16>().ok()?,
                serde_json::from_str::<Value>(raw).ok()?,
            ))
        })
    {
        let code = body["code"].as_str().unwrap_or(if status == 409 {
            "execution_conflict"
        } else {
            "invalid_configuration"
        });
        let message = body["error"].as_str().unwrap_or(code);
        return task_rule(code, status, message, Some(body.clone()));
    }
    eprintln!("[multicc-gateway] task execution session operation failed: {error}");
    task_rule(
        "session_operation_failed",
        500,
        "Task session operation failed",
        None,
    )
}

enum DeleteScope {
    Public,
    Directory { id: String, created_at: Value },
}

const DIRECTORY_CLEANUP: &str = "_pendingSessionCleanup";

fn ensure_deletable_record(record: &Value, force: bool, scope: &DeleteScope) -> Result<(), String> {
    if record.is_null() {
        return Err("Session not found".into());
    }
    if let DeleteScope::Directory { id, created_at } = scope {
        if record["dirId"].as_str() != Some(id.as_str())
            || (!created_at.is_null() && &record["createdAt"] != created_at)
        {
            return Err(fail(
                409,
                "session no longer belongs to this directory cascade",
            ));
        }
    } else if record.get("taskExecutionSlot") == Some(&Value::Bool(true)) {
        return Err("session not found".into());
    }
    if matches!(record["type"].as_str(), Some("aux" | "gateway"))
        || (record["type"] == "commander" && !matches!(scope, DeleteScope::Directory { .. }))
    {
        return Err(fail(400, "系统会话不可单独删除"));
    }
    if js::serde::truthy(&record["taskBoundTaskId"])
        && !force
        && matches!(scope, DeleteScope::Public)
    {
        return Err(refusal(
            400,
            json!({"code":"task_bound_session","taskId":record["taskBoundTaskId"],
            "error":"task-bound 会话不可单独删除（任务 1:1 绑定）；请删除所属任务"}),
        ));
    }
    Ok(())
}

/// Call with session_routes_write held across the stop and subsequent mutation.
async fn stop_terminal(app: &App, id: &str) -> Result<(), String> {
    let running = matches!(
        app.terminals.status(id),
        Some(TerminalStatus::Running { .. })
    );
    let exit = app.terminals.stop(id).await.map_err(|error| {
        eprintln!("[multicc-gateway] could not stop terminal {id}: {error}");
        fail(500, "failed to stop terminal session")
    })?;
    if let Some(error) = exit.filter(|_| running).and_then(|exit| exit.error) {
        eprintln!("[multicc-gateway] stopping terminal {id} reported: {error}");
        return Err(fail(500, "failed to stop terminal session"));
    }
    Ok(())
}

async fn delete(app: &App, id: &str, force: bool, scope: DeleteScope) -> Result<Value, String> {
    let record = owner::read_record(app, id).await?;
    ensure_deletable_record(&record, force, &scope)?;
    check_history_deletion(app, id).await?;
    let directory = owner::read_directory(app, text(&record["dirId"])).await?;
    let records = app.session_records()?;
    let preflight = directory.clone();
    let candidate = record.clone();
    blocking(move || {
        let rows = records.read(|tables| tables.sessions.values().cloned().collect::<Vec<_>>())?;
        worktree_disposal(&preflight, &candidate, &rows, force).map(|_| ())
    })
    .await?;
    let cleanup_directory = match &scope {
        DeleteScope::Directory { id, .. } => Some(JsString::from(id.as_str())),
        _ => None,
    };
    let directory_cascade = cleanup_directory.is_some();
    let (pause, _) =
        owner::pause_for_lifecycle(app, id, owner::PausePolicy::CancelActive, directory_cascade)
            .await?;
    check_history_deletion(app, id).await?;
    if record["kind"] == "terminal" {
        stop_terminal(app, id).await?;
    }
    let (kind, created_at) = (record["kind"].clone(), record["createdAt"].clone());
    let (root, session) = (app.data_root.clone(), id.to_owned());
    let backup = owner::remove(
        app,
        id,
        &pause,
        cleanup_directory,
        move |record, tables| {
            ensure_deletable_record(record, force, &scope)?;
            if record["kind"] != kind || record["createdAt"] != created_at {
                return Err("SESSION_REVISION_CONFLICT".into());
            }
            let dir_id = JsString::from(text(&record["dirId"]));
            let directory = tables
                .directories
                .get(&dir_id)
                .map_or(Value::Null, js::to_serde);
            let rows: Vec<_> = tables.sessions.values().cloned().collect();
            let checkout = worktree_disposal(&directory, record, &rows, force)?;
            if directory_cascade {
                let base = directory["baseBranch"].clone();
                let plan = json!({
                    "force": force,
                    "checkout": checkout.map(|(repo, path, branch)| {
                        json!({"repo":repo,"path":path,"branch":branch,"baseBranch":base})
                    }),
                });
                save_directory_cleanup(tables, &dir_id, text(&record["id"]), &plan)?;
                return Ok((None, None, Some((dir_id, plan))));
            }
            let backup = match &checkout {
                Some((repo, path, branch)) if force => backup_worktree(repo, path, branch)?,
                _ => None,
            };
            Ok((checkout, backup, None))
        },
        move |(checkout, backup, directory), records| async move {
            if let Some((dir_id, plan)) = directory {
                return finish_directory_cleanup(&root, &records, dir_id, &session, plan).await;
            }
            let session_to_clean = session.clone();
            let cleanup = blocking(move || {
                if let Some((repo, path, branch)) = checkout {
                    remove_checkout(&repo, &path, &branch, force)?;
                }
                cleanup_session_files(&root, &session_to_clean)
            })
            .await;
            cleanup.map_err(|error| cleanup_pending(&session, &error, backup.as_ref()))?;
            Ok(backup)
        },
    )
    .await?;
    Ok(json!({"ok":true,"forced":force,"backup":backup}))
}

fn cleanup_session_files(root: &Path, session: &str) -> Result<(), String> {
    cleanup_session_history(root, session)?;
    docs_memory_routes::notes::purge_notes(root, session)
}

fn cleanup_session_history(root: &Path, session: &str) -> Result<(), String> {
    let history = root.join("chat_history");
    for path in [
        chat_history_file::transcript_path(&history, session),
        chat_history_file::visibility_path(&history, session),
    ] {
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    multicc_core::chat_history_index_db::remove_session(&history, session);
    Ok(())
}

fn cleanup_pending(id: &str, error: &str, backup: Option<&Value>) -> String {
    eprintln!("[multicc-gateway] deleted session {id}: cleanup failed: {error}");
    refusal(
        409,
        json!({
            "ok":false,"sessionRemoved":true,"code":"session_cleanup_pending","backup":backup,
            "error":"session deleted, resource cleanup pending"
        }),
    )
}

fn directory_cleanup_plans(row: &V) -> Result<Map<String, Value>, String> {
    match row.get(DIRECTORY_CLEANUP) {
        None | Some(V::Null | V::Undefined) => Ok(Map::new()),
        Some(plans) => match js::to_serde(plans) {
            Value::Object(plans) => Ok(plans),
            _ => Err("invalid directory cleanup plans".into()),
        },
    }
}

fn directory_cleanup_reserves_id(tables: &RecordTables, id: &str) -> bool {
    tables.directories.values().any(|directory| {
        directory
            .get(DIRECTORY_CLEANUP)
            .and_then(|plans| plans.get(id))
            .is_some()
    })
}

fn save_directory_cleanup(
    tables: &mut RecordTables,
    dir_id: &JsString,
    session: &str,
    plan: &Value,
) -> Result<(), String> {
    let directory = tables
        .directories
        .get_mut(dir_id)
        .ok_or("directory not found")?;
    let mut plans = directory_cleanup_plans(directory)?;
    if plans.contains_key(session) {
        return Err("directory session cleanup is already pending".into());
    }
    plans.insert(session.into(), plan.clone());
    quota_guard::set(
        directory,
        DIRECTORY_CLEANUP,
        js::from_serde(&Value::Object(plans)),
    );
    Ok(())
}

async fn finish_directory_cleanup(
    root: &Path,
    records: &Arc<SessionRecords>,
    dir_id: JsString,
    id: &str,
    plan: Value,
) -> Result<Option<Value>, String> {
    owner::check_id(id).map_err(|error| cleanup_pending(id, &error, None))?;
    let invalid = || cleanup_pending(id, "invalid saved directory cleanup plan", None);
    let checkout = plan.get("checkout").ok_or_else(invalid)?;
    let force = plan["force"].as_bool().ok_or_else(invalid)?;
    let (reader, read_dir, read_id, expected) =
        (records.clone(), dir_id.clone(), id.to_owned(), plan.clone());
    blocking(move || {
        reader.read(|tables| {
            if tables
                .sessions
                .get(&JsString::from(read_id.as_str()))
                .is_some()
            {
                return Err("session id was reused".into());
            }
            let directory = tables
                .directories
                .get(&read_dir)
                .ok_or("directory not found")?;
            if directory_cleanup_plans(directory)?.get(&read_id) != Some(&expected) {
                return Err("directory cleanup plan changed concurrently".into());
            }
            Ok(())
        })?
    })
    .await
    .map_err(|error| cleanup_pending(id, &error, None))?;

    let backup = if checkout.is_null() {
        None
    } else {
        let input = |name: &str| {
            checkout[name]
                .as_str()
                .filter(|value| !value.is_empty())
                .ok_or_else(|| cleanup_pending(id, "invalid saved worktree cleanup plan", None))
        };
        directory_list::remove_worktree_report(
            Path::new(input("repo")?),
            Path::new(input("path")?),
            input("branch")?,
            input("baseBranch")?,
            force,
        )
        .await
        .map_err(|error| cleanup_pending(id, &error, None))?
        .get("backup")
        .filter(|backup| !backup.is_null())
        .cloned()
    };
    let (records, root, session) = (records.clone(), root.to_owned(), id.to_owned());
    blocking(move || {
        cleanup_session_files(&root, &session)?;
        owner::transact_records(
            &records,
            "directory.finish-session-cleanup",
            &[],
            std::slice::from_ref(&dir_id),
            |tables| {
                let directory = tables
                    .directories
                    .get_mut(&dir_id)
                    .ok_or("directory not found")?;
                let mut plans = directory_cleanup_plans(directory)?;
                if plans.get(&session) != Some(&plan) {
                    return Err("directory cleanup plan changed concurrently".into());
                }
                plans.remove(&session);
                if let V::Object(fields) = directory {
                    fields.retain(|(key, _)| key != DIRECTORY_CLEANUP);
                }
                if !plans.is_empty() {
                    quota_guard::set(
                        directory,
                        DIRECTORY_CLEANUP,
                        js::from_serde(&Value::Object(plans)),
                    );
                }
                Ok(())
            },
        )
    })
    .await
    .map_err(|error| cleanup_pending(id, &error, backup.as_ref()))?;
    Ok(backup)
}

/// Replay durable cleanup before listing members or removing the parent row.
pub(crate) async fn retry_directory_cleanup(app: &App, dir_id: &str) -> Result<(), Value> {
    let result = async {
        let records = app.session_records()?;
        let _records = app.native_chat.records.lock().await;
        let key = JsString::from(dir_id);
        let read_key = key.clone();
        let reader = records.clone();
        let plans = blocking(move || {
            let read = |tables: &RecordTables| {
                let dir = tables
                    .directories
                    .get(&read_key)
                    .ok_or("directory not found")?;
                directory_cleanup_plans(dir)
            };
            match reader.read(read) {
                Err(error) if error == "STATE_OWNER_RECOVERY_REQUIRED" => {
                    reader.recover()?;
                    reader.read(read)?
                }
                result => result?,
            }
        })
        .await?;
        for (id, plan) in plans {
            finish_directory_cleanup(&app.data_root, &records, key.clone(), &id, plan).await?;
        }
        Ok(())
    };
    result.await.map_err(directory_cascade_error)
}

/// Check inside the same 01 transaction that removes the parent directory.
pub(crate) fn check_directory_removal(tables: &RecordTables, dir_id: &str) -> Result<(), String> {
    let key = JsString::from(dir_id);
    let directory = tables.directories.get(&key).ok_or("directory not found")?;
    if tables.list_by_dir(&V::String(key)).next().is_some() {
        return Err("directory still has sessions".into());
    }
    if !directory_cleanup_plans(directory)?.is_empty() {
        return Err("directory still has pending session cleanup".into());
    }
    Ok(())
}

fn directory_cascade_error(error: String) -> Value {
    error
        .strip_prefix("HTTP:")
        .and_then(|wire| wire.split_once(':'))
        .and_then(|(_, raw)| serde_json::from_str(raw).ok())
        .unwrap_or_else(|| match error.as_str() {
            "session is still active" => json!({"ok":false,"blocked":true,"reasons":["active"],
                "error":"session is still active"}),
            _ if error.starts_with("SESSION_COMMIT_UNCERTAIN") => json!({"ok":false,
                "code":"session_commit_uncertain","error":"Could not confirm the session commit"}),
            _ => {
                json!({"ok":false,"error":"session removal failed","code":"session_remove_failed"})
            }
        })
}

// Check the boxed Send contract of the directory router at integration time.
#[allow(clippy::type_complexity)]
// the boxed Send contract is asserted verbatim on purpose
const _: for<'a> fn(
    &'a App,
    &'a Value,
    bool,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<(), Value>> + Send + 'a>,
> = |app, session, force| Box::pin(destroy_for_directory(app, session, force));

/// The directory router holds directory_write while this callback stops
/// execution and removes the record and workspace under the session write gate.
pub(crate) async fn destroy_for_directory(
    app: &App,
    record: &Value,
    force: bool,
) -> Result<(), Value> {
    let id = record["id"]
        .as_str()
        .filter(|id| owner::check_id(id).is_ok())
        .ok_or_else(|| json!({"ok":false,"error":"invalid session record"}))?;
    let dir_id = record["dirId"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or_else(|| json!({"ok":false,"error":"invalid session directory"}))?;
    let _write = app.session_routes_write.lock().await;
    match delete(
        app,
        id,
        force,
        DeleteScope::Directory {
            id: dir_id.into(),
            created_at: record["createdAt"].clone(),
        },
    )
    .await
    {
        Ok(_) => Ok(()),
        Err(error) if is_not_found(&error) => match owner::read_record(app, id).await {
            Ok(row) if row.is_null() => retry_directory_cleanup(app, dir_id).await,
            _ => Err(directory_cascade_error(error)),
        },
        Err(error) => Err(directory_cascade_error(error)),
    }
}

fn login_terminal_spec(cli: &str) -> Result<(&'static str, &'static str), String> {
    Ok(match cli {
        "commandcode" => ("commandcode-login", "Command Code 官方账号登录"),
        "codebuddy" => ("codebuddy-login", "WorkBuddy 登录"),
        "claude" => ("claude-auth-login", "Claude 登录"),
        "codex" => ("codex-login", "Codex 登录"),
        _ => return Err("unknown login terminal".into()),
    })
}

#[allow(dead_code)]
// kept: not reachable from the Rust front door yet; wiring lands with the remaining no-node batches
pub(crate) fn login_terminal_flow(cli: &str) -> Result<&'static str, String> {
    login_terminal_spec(cli).map(|(flow, _)| flow)
}

fn login_terminal_matches(row: &V, cli: &str, flow: &str) -> bool {
    row.get("loginFlow") == Some(&V::from(flow))
        && row.get("cli") == Some(&V::from(cli))
        && row.get("kind") == Some(&V::from("terminal"))
        && row.get("taskExecutionSlot") != Some(&V::Bool(true))
}

fn login_terminal_ids(
    tables: &RecordTables,
    cli: &str,
    flow: &str,
) -> Result<Vec<JsString>, String> {
    let canonical = JsString::from(flow);
    if tables
        .sessions
        .get(&canonical)
        .is_some_and(|row| !login_terminal_matches(row, cli, flow))
    {
        return Err(fail(409, "login terminal id is occupied"));
    }
    if directory_cleanup_reserves_id(tables, flow) {
        return Err(fail(409, "session resource cleanup is still pending"));
    }
    let mut ids = vec![canonical.clone()];
    for row in tables
        .sessions
        .values()
        .filter(|row| login_terminal_matches(row, cli, flow))
    {
        if js::truthy_opt(row.get("worktreePath")) {
            return Err(fail(409, "login terminal still owns a worktree"));
        }
        let Some(V::String(id)) = row.get("id") else {
            return Err("invalid login terminal id".into());
        };
        if !id.is_well_formed() {
            return Err("invalid login terminal id".into());
        }
        owner::check_id(&id.to_string_lossy())?;
        if id != &canonical {
            ids.push(id.clone());
        }
    }
    Ok(ids)
}

fn default_login_directory(tables: &RecordTables, cli: &str) -> Result<JsString, String> {
    let selected = tables
        .directories
        .values()
        .find(|row| js::truthy_opt(row.get("path")))
        .or_else(|| {
            if cli == "commandcode" {
                None
            } else {
                tables.directories.values().next()
            }
        });
    match selected.and_then(|row| row.get("id")) {
        Some(V::String(id)) => Ok(id.clone()),
        _ => Err("no directory available".into()),
    }
}

fn login_directory(
    tables: &RecordTables,
    cli: &str,
    dir_id: Option<&JsString>,
) -> Result<JsString, String> {
    let Some(dir_id) = dir_id else {
        return default_login_directory(tables, cli);
    };
    tables
        .directories
        .get(dir_id)
        .ok_or("directory not found")?;
    Ok(dir_id.clone())
}

/// Read under the PTY flow admission lock before asking the terminal owner to
/// stop the old panes. The canonical ID also covers a pane left by a restart.
#[allow(dead_code)]
// kept: not reachable from the Rust front door yet; wiring lands with the remaining no-node batches
pub(crate) async fn login_terminal_stop_ids(app: &App, cli: &str) -> Result<Vec<String>, String> {
    let flow = login_terminal_flow(cli)?;
    let cli = cli.to_owned();
    let records = app.session_records()?;
    blocking(move || {
        records.read(|tables| {
            default_login_directory(tables, &cli)?;
            login_terminal_ids(tables, &cli, flow)
                .map(|ids| ids.iter().map(JsString::to_string_lossy).collect())
        })?
    })
    .await
}

pub(super) async fn open_login_terminal(app: &App, cli: &str) -> Result<Value, String> {
    let (flow, label) = login_terminal_spec(cli)?;
    let (record, reused) = login_record(app, cli, flow, label, None, None).await?;
    Ok(json!({"ok":true,"sessionId":record["id"],"reused":reused}))
}

pub(super) async fn open_codebuddy_login_terminal(
    app: &App,
    label: &str,
    login_env: Option<Value>,
) -> Result<Value, String> {
    let (record, reused) =
        login_record(app, "codebuddy", "codebuddy-login", label, None, login_env).await?;
    Ok(json!({
        "ok": true,
        "sessionId": record["id"],
        "reused": reused,
        "url": format!("/?id={}", text(&record["id"])),
    }))
}

async fn vendor_terminal(app: &App, id: &str) -> Result<Value, String> {
    let record = owner::read_record(app, id).await?;
    if record.is_null() {
        return Err("session not found".into());
    }
    let cli = text(&record["cli"]);
    if !matches!(cli, "commandcode" | "codebuddy" | "qoder" | "agy") {
        return Err(fail(
            400,
            &format!("cli {cli} does not use vendor terminal login"),
        ));
    }
    let family = cli_capability::family_of(cli).ok_or("missing CLI family")?;
    let (mut terminal, _) = login_record(
        app,
        cli,
        &format!("{cli}-login"),
        &format!("{} 登录", family.name),
        Some(text(&record["dirId"])),
        None,
    )
    .await?;
    terminal["url"] = json!(format!("/?id={}", text(&terminal["id"])));
    Ok(terminal)
}

async fn login_record(
    app: &App,
    cli: &str,
    flow: &str,
    label: &str,
    dir_id: Option<&str>,
    login_env: Option<Value>,
) -> Result<(Value, bool), String> {
    let flow = flow.to_owned();
    let cli = cli.to_owned();
    let label = label.to_owned();
    let dir_id = dir_id.map(JsString::from);
    let cwd = app.home_dir.join(".multicc/login-workspaces").join(&flow);
    let records = app.session_records()?;
    let (read_cli, read_flow, read_dir) = (cli.clone(), flow.clone(), dir_id.clone());
    let (ids, directory) = blocking(move || {
        records.read(|tables| {
            Ok((
                login_terminal_ids(tables, &read_cli, &read_flow)?,
                login_directory(tables, &read_cli, read_dir.as_ref())?,
            ))
        })?
    })
    .await?;
    for prior in &ids {
        stop_terminal(app, &prior.to_string_lossy()).await?;
    }
    owner::write_records(app, move |records| {
        let key = JsString::from(flow.as_str());
        owner::transact_sessions(records, "http.login-terminal", &ids, |tables| {
            if login_terminal_ids(tables, &cli, &flow)? != ids
                || login_directory(tables, &cli, dir_id.as_ref())? != directory
            {
                return Err("SESSION_REVISION_CONFLICT".into());
            }
            let directory = js::to_serde(&V::String(directory.clone()));
            let existing = tables.sessions.get(&key).map(js::to_serde);
            std::fs::create_dir_all(&cwd).map_err(|e| e.to_string())?;
            for old in ids.iter().filter(|id| *id != &key) {
                tables.sessions.remove(old);
            }
            let expected_env = login_env.clone().unwrap_or(Value::Null);
            if let Some(record) = existing.filter(|row| {
                row["dirId"] == directory
                    && row["cwd"] == json!(cwd)
                    && row["provider"].is_null()
                    && row.get("loginEnv").cloned().unwrap_or(Value::Null) == expected_env
            }) {
                return Ok((record, true));
            }
            let now = iso_timestamp_now();
            let mut record = json!({"id":flow,"dirId":directory,"cli":cli,"kind":"terminal","label":label,
                "loginFlow":flow,"cwd":cwd,"cliSessionId":null,"provider":null,"streaming":false,
                "worktreePath":null,"branch":null,"createdAt":now,"lastWorkAt":now,"workspaceState":"awake",
                "autoCommit":false,"autoContinue":true});
            if let Some(env_map) = login_env.filter(|v| v.is_object()) {
                record["loginEnv"] = env_map;
            }
            tables.sessions.insert(js::from_serde(&record))?;
            Ok((record, false))
        })
    }).await
}

async fn terminal_restart_record(app: &App, id: &str) -> Result<Value, String> {
    owner::check_id(id)?;
    let record = owner::read_record(app, id).await?;
    if record.is_null() || record.get("taskExecutionSlot") == Some(&Value::Bool(true)) {
        return Err("Session not found".into());
    }
    if record["kind"] != "terminal" {
        return Err(fail(400, "restart only applies to terminal sessions"));
    }
    if !record["loginFlow"].is_string()
        && matches!(
            record["workspaceState"].as_str(),
            Some("hibernated" | "hibernating" | "thawing")
        )
    {
        return Err("workspace restoration required".into());
    }
    Ok(record)
}

fn terminal_restart_spec(record: &Value) -> Result<TerminalSpec, String> {
    let flow = record["loginFlow"].as_str();
    let cli = text(&record["cli"]);
    if flow.is_none()
        && (record["provider"]
            .as_str()
            .is_some_and(|provider| !matches!(provider, "" | "_default_"))
            || !record["providerSelection"].is_null()
            || js::serde::truthy(&record["cliAccounts"][cli]))
    {
        return Err(refusal(
            409,
            json!({
                "code":"terminal_account_route_unavailable",
                "error":"The configured terminal provider or account needs a resolved launch environment",
            }),
        ));
    }
    let command = super::terminal_command_for_session(record, TerminalOptions::default())?;
    let mut env = Vec::new();
    if let Some(login_env) = record.get("loginEnv").filter(|value| !value.is_null()) {
        let values = login_env
            .as_object()
            .ok_or("invalid login terminal environment")?;
        for (key, value) in values {
            let value = match value {
                Value::Null => None,
                Value::String(value) => Some(OsString::from(value.as_str())),
                _ => return Err("invalid login terminal environment value".into()),
            };
            env.push((OsString::from(key.as_str()), value));
        }
    }
    if flow == Some("commandcode-login") {
        let key = OsStr::new("COMMAND_CODE_API_KEY");
        env.retain(|(name, _)| name.as_os_str() != key);
        env.push((key.to_owned(), Some(OsString::new())));
    }
    Ok(TerminalSpec {
        program: command.executable,
        args: command.args,
        cwd: None,
        env,
        size: TerminalSize::default(),
        backend: if cfg!(unix) {
            TerminalBackend::Tmux
        } else {
            TerminalBackend::Direct
        },
    })
}

fn reset_terminal_thread(row: &mut Value) -> Result<(), String> {
    row["cliSessionId"] = Value::Null;
    row.as_object_mut()
        .ok_or("invalid session record")?
        .remove("_streamSessionId");
    row["workspaceState"] = json!("awake");
    Ok(())
}

async fn reset_terminal(app: &App, id: &str, record: Value) -> Result<Value, String> {
    let cwd = if record["loginFlow"].is_string() {
        let path = app.home_dir.join(".multicc/login-workspaces").join(id);
        let create = path.clone();
        blocking(move || std::fs::create_dir_all(create).map_err(|e| e.to_string())).await?;
        path
    } else {
        let target = recovery_target(app, id, &record).await?;
        if target.shared_owner.is_some() {
            return Err("workspace_identity_conflict".into());
        }
        directory_list::validate_worktree(&target.repo, &target.path, &target.branch).await?;
        target.path
    };
    stop_terminal(app, id).await?;
    let cursor = cwd.clone();
    owner::change_record(app, id, move |row, busy| {
        if busy || *row != record {
            return Err("SESSION_REVISION_CONFLICT".into());
        }
        reset_terminal_thread(row)?;
        if row["loginFlow"].is_string() {
            row["cwd"] = json!(cursor);
        } else {
            row["worktreePath"] = json!(cursor);
            row["branch"] = json!(format!("multicc/{}", text(&row["id"])));
        }
        Ok(())
    })
    .await
}

#[allow(dead_code)]
// kept: not reachable from the Rust front door yet; wiring lands with the remaining no-node batches
pub(super) async fn prepare_terminal_restart(app: &App, id: &str) -> Result<Value, String> {
    let record = terminal_restart_record(app, id).await?;
    reset_terminal(app, id, record).await
}

#[allow(dead_code)]
// kept: not reachable from the Rust front door yet; wiring lands with the remaining no-node batches
pub(super) async fn restart_terminal<F>(
    app: &App,
    id: &str,
    build: impl FnOnce(Value) -> F,
) -> Result<Value, String>
where
    F: Future<Output = Result<TerminalSpec, String>>,
{
    let record = terminal_restart_record(app, id).await?;
    let mut fresh = record.clone();
    reset_terminal_thread(&mut fresh)?;
    let spec = build(fresh).await?;
    let record = reset_terminal(app, id, record).await?;
    let cwd = if record["loginFlow"].is_string() {
        &record["cwd"]
    } else {
        &record["worktreePath"]
    };
    let cwd = cwd.as_str().ok_or("missing terminal working directory")?;
    start_terminal_at(app, id, spec, Path::new(cwd)).await?;
    Ok(json!({"ok":true,"cwd":cwd}))
}

async fn start_terminal_at(
    app: &App,
    id: &str,
    mut spec: TerminalSpec,
    cwd: &Path,
) -> Result<(), String> {
    spec.cwd = Some(cwd.to_owned());
    app.terminals.start(id, spec).await.map_err(|error| {
        eprintln!("[multicc-gateway] could not start terminal {id}: {error}");
        fail(500, "failed to start terminal session")
    })?;
    Ok(())
}

fn resolve_executable_path(program: &OsStr) -> Result<PathBuf, String> {
    let direct = Path::new(program);
    if direct.is_absolute() {
        return direct
            .canonicalize()
            .map_err(|e| format!("terminal executable unavailable: {e}"));
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(program);
            if candidate.is_file() {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    if candidate
                        .metadata()
                        .map(|m| m.permissions().mode() & 0o111 != 0)
                        .unwrap_or(false)
                    {
                        return candidate
                            .canonicalize()
                            .map_err(|e| format!("terminal executable unavailable: {e}"));
                    }
                }
                #[cfg(not(unix))]
                return candidate
                    .canonicalize()
                    .map_err(|e| format!("terminal executable unavailable: {e}"));
            }
        }
    }
    Err(format!(
        "terminal executable not found in PATH: {}",
        program.to_string_lossy()
    ))
}

fn read_claude_base_settings(app: &App) -> (PathBuf, Option<Value>) {
    let home = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| app.home_dir.join(".claude"));
    let _ = std::fs::create_dir_all(&home);
    let path = home.join("settings.json");
    let base = std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .filter(|v| v.is_object());
    (home, base)
}

fn prepare_codex_terminal_home(
    app: &App,
    id: &str,
    record: &Value,
    now_ms: u64,
) -> Result<(PathBuf, Option<PathBuf>), String> {
    let provider_id = record["provider"]
        .as_str()
        .map(str::trim)
        .filter(|p| !p.is_empty() && *p != "_default_");
    let account_id = record["cliAccounts"]["codex"]
        .as_str()
        .map(str::trim)
        .filter(|a| !a.is_empty());
    let managed = provider_id.is_some()
        || account_id.is_some()
        || record["managedCodexHome"] == true
        || record["useManagedCodexHome"] == true;
    if !managed {
        let home = std::env::var_os("CODEX_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| app.home_dir.join(".codex"));
        std::fs::create_dir_all(&home).map_err(|e| e.to_string())?;
        return Ok((home, None));
    }
    let managed_root = app.data_root.join("codex-terminal-homes");
    std::fs::create_dir_all(&managed_root).map_err(|e| e.to_string())?;
    let managed_home = managed_root.join(format!("{id}-{now_ms}"));
    std::fs::create_dir_all(&managed_home).map_err(|e| e.to_string())?;
    if let Some(pid) = provider_id {
        let providers_path = app.data_root.join("providers.json");
        if let Ok(Some(Value::Array(list))) = multicc_core::provider_store::read(&providers_path) {
            if let Some(provider) = list
                .iter()
                .find(|p| p["id"].as_str() == Some(pid) && p["appType"].as_str() == Some("codex"))
            {
                if let Some(cfg) = provider["settingsConfig"]["config"].as_str() {
                    let _ = std::fs::write(managed_home.join("config.toml"), cfg);
                }
                if let Some(auth) = provider["settingsConfig"]["auth"].as_object() {
                    let _ = multicc_core::state_file::write_json_atomic(
                        &managed_home.join("auth.json"),
                        &Value::Object(auth.clone()),
                    );
                }
            }
        }
    }
    Ok((managed_home, Some(managed_root)))
}

fn spawn_terminal_exit_watcher(
    app: Arc<App>,
    id: String,
    epoch: u64,
    handle: crate::terminal::TerminalHandle,
) {
    tokio::spawn(async move {
        let exit = handle.wait().await;
        if crate::terminal::is_tmux_detach_exit(&exit) {
            return;
        }
        if exit.requested && app.terminals.has_tmux_session(&id).await {
            return;
        }
        let root = app.data_root.clone();
        let sid = id.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let now = multicc_core::auth_runtime::now_ms().max(0.0) as u64;
            let _ = multicc_core::turn_hook::runtime::exited(&root, &sid, epoch, now);
        })
        .await;
    });
}

async fn launch_managed_terminal(
    app: &Arc<App>,
    id: &str,
    record: &Value,
    cwd: &Path,
) -> Result<crate::terminal::TerminalHandle, String> {
    if record["loginFlow"].is_string() {
        let mut spec = terminal_restart_spec(record)?;
        spec.cwd = Some(cwd.to_owned());
        return app.terminals.start(id, spec).await.map_err(|error| {
            eprintln!("[multicc-gateway] could not start login terminal {id}: {error}");
            fail(500, "failed to start terminal session")
        });
    }

    let cli = text(&record["cli"]);
    let base_command = super::terminal_command_for_session(record, TerminalOptions::default())?;
    let mut env: Vec<(OsString, Option<OsString>)> = Vec::new();
    let backend = if cfg!(unix) && resolve_executable_path(OsStr::new("tmux")).is_ok() {
        TerminalBackend::Tmux
    } else {
        TerminalBackend::Direct
    };

    if matches!(cli, "claude" | "codex") {
        let now_ms = multicc_core::auth_runtime::now_ms().max(0.0) as u64;
        let data_root = app.data_root.clone();
        let hook_bin = app.data_root.join("turn-hooks/bin");
        let gateway_exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let cwd_buf = cwd.to_owned();
        let sid = id.to_owned();
        let cli_owned = cli.to_owned();
        let raw_exec = base_command.executable.clone();
        let record_clone = record.clone();
        let app_clone = Arc::clone(app);

        let (prepared, cli_home, managed_root) = blocking(move || {
            let abs_exec = resolve_executable_path(&raw_exec)?;
            let _ = std::fs::create_dir_all(&hook_bin);
            let (cli_home, managed_root, claude_base) = if cli_owned == "codex" {
                let (home, mroot) =
                    prepare_codex_terminal_home(&app_clone, &sid, &record_clone, now_ms)?;
                (Some(home), mroot, None)
            } else {
                let (home, base) = read_claude_base_settings(&app_clone);
                (Some(home), None, base)
            };
            let ultracode = record_clone["effort"].as_str() == Some("ultracode")
                || record_clone["claudeWorkflow"] == true;
            let prepared = multicc_core::turn_hook::runtime::prepare(
                &data_root,
                multicc_core::turn_hook::runtime::TerminalLaunch {
                    session: &sid,
                    cli: &cli_owned,
                    cwd: &cwd_buf,
                    executable: &abs_exec,
                    cli_home: cli_home.as_deref(),
                    managed_codex_root: managed_root.as_deref(),
                    claude_base_settings: claude_base.as_ref(),
                    hook_bin: &hook_bin,
                    gateway: &gateway_exe,
                    ultracode,
                },
                now_ms,
            )?;
            Ok((prepared, cli_home, managed_root))
        })
        .await?;

        let opts = TerminalOptions {
            executable: Some(prepared.executable.as_os_str()),
            claude_settings: prepared.claude_settings.as_deref().map(Path::as_os_str),
            codex_configs: &prepared.codex_configs,
            ..Default::default()
        };
        let command = super::terminal_command_for_session(record, opts)?;

        env.extend(prepared.env);
        if cli == "codex" {
            if let Some(home) = &cli_home {
                env.push(("CODEX_HOME".into(), Some(home.as_os_str().to_owned())));
            }
        }
        let spec = TerminalSpec {
            program: command.executable,
            args: command.args,
            cwd: Some(cwd.to_owned()),
            env,
            size: TerminalSize::default(),
            backend,
        };
        let epoch = prepared.epoch;
        match app.terminals.start(id, spec).await {
            Ok(handle) => {
                let root = app.data_root.clone();
                let sid = id.to_owned();
                let cwd_canon = cwd.canonicalize().unwrap_or_else(|_| cwd.to_owned());
                let mroot = managed_root.clone();
                let mhome = cli_home.clone();
                blocking(move || {
                    let _ = multicc_core::turn_hook::runtime::started(&root, &sid, epoch)?;
                    if let (Some(managed_root), Some(managed_home)) = (mroot, mhome) {
                        let lease = crate::app::turn_ledger::CodexLease {
                            epoch,
                            cwd: cwd_canon,
                            managed_root: managed_root.canonicalize().unwrap_or(managed_root),
                            managed_home: managed_home.canonicalize().unwrap_or(managed_home),
                        };
                        let _ = crate::app::turn_ledger::save_codex_lease(&root, &sid, &lease);
                    } else {
                        let _ = crate::app::turn_ledger::clear_codex_lease(&root, &sid);
                    }
                    Ok(())
                })
                .await?;
                spawn_terminal_exit_watcher(Arc::clone(app), id.to_owned(), epoch, handle.clone());
                return Ok(handle);
            }
            Err(error) => {
                let root = app.data_root.clone();
                let sid = id.to_owned();
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = multicc_core::turn_hook::runtime::aborted(&root, &sid, epoch);
                })
                .await;
                eprintln!("[multicc-gateway] could not start terminal {id}: {error}");
                return Err(fail(500, "failed to start terminal session"));
            }
        }
    }

    let spec = TerminalSpec {
        program: base_command.executable,
        args: base_command.args,
        cwd: Some(cwd.to_owned()),
        env,
        size: TerminalSize::default(),
        backend,
    };
    app.terminals.start(id, spec).await.map_err(|error| {
        eprintln!("[multicc-gateway] could not start terminal {id}: {error}");
        fail(500, "failed to start terminal session")
    })
}

pub(super) async fn restart_managed_terminal(app: &Arc<App>, id: &str) -> Result<Value, String> {
    let record = terminal_restart_record(app, id).await?;
    let record = reset_terminal(app, id, record).await?;
    let cwd = if record["loginFlow"].is_string() {
        &record["cwd"]
    } else {
        &record["worktreePath"]
    };
    let cwd = cwd.as_str().ok_or("missing terminal working directory")?;
    let _handle = launch_managed_terminal(app, id, &record, Path::new(cwd)).await?;
    Ok(json!({"ok":true,"cwd":cwd}))
}

pub(super) async fn attach_or_start_terminal(
    app: &Arc<App>,
    id: &str,
) -> Result<(crate::terminal::TerminalHandle, String), String> {
    owner::check_id(id)?;
    let record = owner::read_record(app, id).await?;
    if record.is_null() || record.get("taskExecutionSlot") == Some(&Value::Bool(true)) {
        return Err(fail(404, "Session not found"));
    }
    if record["kind"] != "terminal" {
        return Err(fail(400, "session is not a terminal"));
    }
    let cli = text(&record["cli"]).to_owned();
    if let Some(handle) = app
        .terminals
        .get(id)
        .filter(|h| matches!(h.status(), TerminalStatus::Running { .. }))
    {
        return Ok((handle, cli));
    }
    if app.terminals.has_tmux_session(id).await {
        let handle = app
            .terminals
            .attach_tmux(id, TerminalSize::default())
            .await
            .map_err(|error| {
                eprintln!("[multicc-gateway] could not reattach terminal {id}: {error}");
                fail(500, "failed to attach terminal session")
            })?;
        let root = app.data_root.clone();
        let sid = id.to_owned();
        let existing_epoch = tokio::task::spawn_blocking(move || {
            multicc_core::turn_hook::runtime::view(&root, &sid)
                .ok()
                .and_then(|v| v.launch["epoch"].as_u64())
        })
        .await
        .ok()
        .flatten();
        if let Some(epoch) = existing_epoch {
            spawn_terminal_exit_watcher(Arc::clone(app), id.to_owned(), epoch, handle.clone());
        }
        return Ok((handle, cli));
    }
    let cwd = if record["loginFlow"].is_string() {
        record["cwd"].as_str()
    } else {
        record["worktreePath"]
            .as_str()
            .or_else(|| record["cwd"].as_str())
    };
    let cwd = cwd
        .filter(|c| !c.is_empty())
        .ok_or_else(|| fail(400, "missing terminal working directory"))?;
    let handle = launch_managed_terminal(app, id, &record, Path::new(cwd)).await?;
    Ok((handle, cli))
}

fn same_workspace_record(current: &Value, expected: &Value) -> bool {
    [
        "id",
        "createdAt",
        "kind",
        "dirId",
        "workspaceState",
        "workspaceId",
        "worktreePath",
        "branch",
        "workspaceOwnerSessionId",
        "workspaceBaseCommit",
        "taskExecutionSlot",
        "loginFlow",
    ]
    .iter()
    .all(|key| current[*key] == expected[*key])
}

struct RecoveryTarget {
    directory: Value,
    repo: PathBuf,
    path: PathBuf,
    branch: String,
    shared_owner: Option<(String, Value)>,
}

async fn recovery_target(app: &App, id: &str, record: &Value) -> Result<RecoveryTarget, String> {
    owner::check_id(id)?;
    if record["id"] != id || record["loginFlow"].is_string() || record["taskExecutionSlot"] == true
    {
        return Err("workspace_identity_conflict".into());
    }
    let directory = owner::read_directory(app, text(&record["dirId"])).await?;
    if directory.is_null() {
        return Err("directory not found".into());
    }
    let owner_id = record["workspaceOwnerSessionId"]
        .as_str()
        .filter(|value| !value.is_empty())
        .unwrap_or(id);
    let shared_owner = if owner_id == id {
        None
    } else {
        let row = owner::read_record(app, owner_id).await?;
        if row["id"] != owner_id
            || row["dirId"] != record["dirId"]
            || row["taskExecutionSlot"] == true
            || row["loginFlow"].is_string()
            || js::serde::truthy(&row["workspaceOwnerSessionId"])
            || !matches!(row["workspaceState"].as_str(), None | Some("" | "awake"))
        {
            return Err("workspace_owner_unavailable".into());
        }
        Some((owner_id.to_owned(), row))
    };
    let registered = directory.clone();
    let id = owner_id.to_owned();
    let (repo, path, branch, _) = blocking(move || checkout(&registered, &id)).await?;
    let legacy_path = Path::new(text(&directory["path"]))
        .join(WORKTREE_SUBDIR)
        .join(owner_id);
    for row in std::iter::once(record).chain(shared_owner.iter().map(|(_, row)| row)) {
        if row["branch"].as_str().is_some_and(|value| value != branch)
            || row["worktreePath"]
                .as_str()
                .is_some_and(|value| Path::new(value) != path && Path::new(value) != legacy_path)
        {
            return Err("workspace_identity_conflict".into());
        }
    }
    Ok(RecoveryTarget {
        directory,
        repo,
        path,
        branch,
        shared_owner,
    })
}

pub(super) async fn prepare_terminal_workspace(app: &App, id: &str) -> Result<(), String> {
    let record = owner::read_record(app, id).await?;
    if record["kind"] != "terminal" || record["loginFlow"].is_string() {
        return Ok(());
    }
    let needs_restore = match record["workspaceState"].as_str() {
        Some("hibernated") => true,
        None | Some("" | "awake") => match record["worktreePath"].as_str() {
            Some(path) => !tokio::fs::try_exists(path)
                .await
                .map_err(|error| error.to_string())?,
            None => true,
        },
        _ => false,
    };
    if needs_restore {
        restore_session_workspace(app, id).await?;
    }
    Ok(())
}

pub(super) async fn restore_session_workspace(app: &App, id: &str) -> Result<Value, String> {
    let expected = owner::read_record(app, id).await?;
    let dir_id = expected["dirId"].as_str().ok_or("directory not found")?;
    if !matches!(
        expected["workspaceState"].as_str(),
        None | Some("" | "awake" | "hibernated")
    ) {
        return Err("workspace_restore_unavailable".into());
    }
    // ensure_workspace_directory takes directory_write internally.
    let ready = directory_list::ensure_workspace_directory(app, dir_id).await?;
    let _directory = app.directory_write.lock().await;
    let _write = app.session_routes_write.lock().await;
    let (pause, _) = owner::pause_and_wait(app, id, owner::PausePolicy::Restore).await?;
    if !same_workspace_record(&owner::read_record(app, id).await?, &expected)
        || matches!(
            app.terminals.status(id),
            Some(TerminalStatus::Running { .. })
        )
    {
        return Err("SESSION_REVISION_CONFLICT".into());
    }
    let target = recovery_target(app, id, &expected).await?;
    if ready.id != dir_id
        || target.repo != ready.path
        || target.directory["baseBranch"].as_str() != Some(ready.base_branch.as_str())
    {
        return Err("SESSION_REVISION_CONFLICT".into());
    }
    let restored = if target.shared_owner.is_some() {
        target.path.clone()
    } else {
        directory_list::restore_worktree(&target.repo, id, &ready.base_branch).await?
    };
    let restored = json!({"worktreePath":restored,"branch":&target.branch});
    persist_workspace_recovery(app, id, expected, restored, target, &pause).await
}

#[allow(dead_code)]
// kept: not reachable from the Rust front door yet; wiring lands with the remaining no-node batches
pub(super) async fn commit_workspace_recovery(
    app: &App,
    id: &str,
    expected: &Value,
    restored: &Value,
) -> Result<Value, String> {
    let (pause, _) = owner::pause_and_wait(app, id, owner::PausePolicy::Restore).await?;
    let target = recovery_target(app, id, expected).await?;
    persist_workspace_recovery(app, id, expected.clone(), restored.clone(), target, &pause).await
}

async fn persist_workspace_recovery(
    app: &App,
    id: &str,
    expected: Value,
    restored: Value,
    target: RecoveryTarget,
    pause: &owner::PausedSession,
) -> Result<Value, String> {
    let path = restored["worktreePath"]
        .as_str()
        .ok_or("missing restored worktree path")?;
    if Path::new(path) != target.path
        || restored
            .get("branch")
            .is_some_and(|branch| branch.as_str() != Some(target.branch.as_str()))
    {
        return Err("workspace_identity_conflict".into());
    }
    directory_list::validate_worktree(&target.repo, &target.path, &target.branch).await?;
    owner::change_restored_workspace(app, id, pause, move |tables, row, busy| {
        if busy {
            return Err("session is still active".into());
        }
        let directory = tables
            .directories
            .get(&JsString::from(text(&expected["dirId"])))
            .map(js::to_serde)
            .ok_or("directory not found")?;
        if !same_workspace_record(row, &expected)
            || ["path", "baseBranch"]
                .iter()
                .any(|key| directory[*key] != target.directory[*key])
            || target
                .shared_owner
                .as_ref()
                .is_some_and(|(owner_id, expected)| {
                    let current = tables
                        .sessions
                        .get(&JsString::from(owner_id.as_str()))
                        .map(js::to_serde);
                    !current.is_some_and(|current| same_workspace_record(&current, expected))
                })
        {
            return Err("SESSION_REVISION_CONFLICT".into());
        }
        row["worktreePath"] = json!(target.path);
        row["branch"] = json!(target.branch);
        for key in ["workspaceId", "workspaceBaseCommit"] {
            if let Some(value) = restored.get(key) {
                row[key] = value.clone();
            }
        }
        row["workspaceState"] = json!("awake");
        row["workspaceStateErrorCode"] = Value::Null;
        Ok(())
    })
    .await
}

fn safe_carry_relative(relative: &str) -> bool {
    if relative.is_empty() || relative.contains('\0') || relative.contains('\\') {
        return false;
    }
    let bytes = relative.as_bytes();
    if bytes[0] == b'/' || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
    {
        return false;
    }
    relative
        .split('/')
        .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
}

fn contained_carry_destination(root: &Path, relative: &str) -> std::io::Result<PathBuf> {
    if !safe_carry_relative(relative) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid carry path",
        ));
    }
    let target = root.join(relative);
    let mut ancestor = target.parent();
    while let Some(path) = ancestor {
        if path == root {
            return Ok(target);
        }
        if std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_symlink()) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("carry path crosses a symbolic link: {}", path.display()),
            ));
        }
        ancestor = path.parent();
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        "invalid carry destination",
    ))
}

#[cfg(unix)]
fn copy_carry_link(from: &Path, to: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(std::fs::read_link(from)?, to)
}

#[cfg(windows)]
fn copy_carry_link(from: &Path, to: &Path) -> std::io::Result<()> {
    let link = std::fs::read_link(from)?;
    if from.is_dir() {
        std::os::windows::fs::symlink_dir(link, to)
    } else {
        std::os::windows::fs::symlink_file(link, to)
    }
}

fn copy_carry_entry(from: &Path, to: &Path) -> std::io::Result<()> {
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let meta = std::fs::symlink_metadata(from)?;
    if let Ok(dest) = std::fs::symlink_metadata(to) {
        if !(meta.is_dir() && dest.is_dir()) {
            if meta.is_file()
                && dest.is_file()
                && meta.len() == dest.len()
                && std::fs::read(from)? == std::fs::read(to)?
            {
                return Ok(());
            }
            if meta.is_symlink()
                && dest.is_symlink()
                && std::fs::read_link(from)? == std::fs::read_link(to)?
            {
                return Ok(());
            }
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!("carry destination already exists: {}", to.display()),
            ));
        }
    }
    if meta.is_symlink() {
        return copy_carry_link(from, to);
    }
    if meta.is_dir() {
        std::fs::create_dir_all(to)?;
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            copy_carry_entry(&entry.path(), &to.join(entry.file_name()))?;
        }
        std::fs::set_permissions(to, meta.permissions())?;
    } else if meta.is_file() {
        let mut dest = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(to)?;
        let mut source = std::fs::File::open(from)?;
        std::io::copy(&mut source, &mut dest)?;
        std::fs::set_permissions(to, meta.permissions())?;
    } else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "unsupported untracked file type",
        ));
    }
    Ok(())
}

struct CarryPatchFile(PathBuf);

impl CarryPatchFile {
    fn new(data: &[u8]) -> std::io::Result<Self> {
        use std::io::Write as _;
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("multicc-carry-{}-{id}.patch", std::process::id()));
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            match options.open(&path) {
                Ok(mut file) => {
                    let tmp = Self(path);
                    file.write_all(data)?;
                    return Ok(tmp);
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
    }
}

impl Drop for CarryPatchFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

struct CarryPayload {
    source_worktree: PathBuf,
    patch: Vec<u8>,
    untracked: Vec<String>,
}

impl CarryPayload {
    fn has_content(&self) -> bool {
        !self.patch.iter().all(|byte| byte.is_ascii_whitespace()) || !self.untracked.is_empty()
    }
}

fn collect_carry_payload(source_worktree: &Path) -> Result<CarryPayload, String> {
    let patch = git_raw(
        source_worktree,
        &["diff", "--binary", "--full-index", "HEAD"],
    )?;
    let listing = git_raw(
        source_worktree,
        &["ls-files", "--others", "--exclude-standard", "-z"],
    )?;
    let untracked: Vec<String> = listing
        .split(|byte| *byte == 0)
        .filter(|slice| !slice.is_empty())
        .filter_map(|slice| std::str::from_utf8(slice).ok())
        .filter(|name| safe_carry_relative(name))
        .map(str::to_owned)
        .collect();
    Ok(CarryPayload {
        source_worktree: source_worktree.to_owned(),
        patch,
        untracked,
    })
}

fn apply_carry_payload(target_worktree: &Path, payload: &CarryPayload) -> Result<Value, String> {
    if !payload.patch.iter().all(|byte| byte.is_ascii_whitespace()) {
        let tmp = CarryPatchFile::new(&payload.patch).map_err(|error| {
            refusal(
                409,
                json!({
                    "ok": false,
                    "blocked": true,
                    "code": "carry_apply_failed",
                    "reasons": ["carry_apply_failed"],
                    "error": format!("failed to stage carry patch: {error}"),
                }),
            )
        })?;
        let tmp_str = tmp.0.to_string_lossy().into_owned();
        if let Err(err) = git(target_worktree, &["apply", "--whitespace=nowarn", &tmp_str]) {
            return Err(refusal(
                409,
                json!({
                    "ok": false,
                    "blocked": true,
                    "code": "carry_apply_failed",
                    "reasons": ["carry_apply_failed"],
                    "error": format!("carry patch does not apply to the target repository: {err}"),
                }),
            ));
        }
    }
    for name in &payload.untracked {
        let from = payload.source_worktree.join(name);
        let to = contained_carry_destination(target_worktree, name).map_err(|error| {
            refusal(
                409,
                json!({
                    "ok": false,
                    "blocked": true,
                    "code": "carry_apply_failed",
                    "reasons": ["carry_apply_failed"],
                    "error": format!("carry untracked path rejected ({name}): {error}"),
                }),
            )
        })?;
        copy_carry_entry(&from, &to).map_err(|error| {
            refusal(
                409,
                json!({
                    "ok": false,
                    "blocked": true,
                    "code": "carry_apply_failed",
                    "reasons": ["carry_apply_failed"],
                    "error": format!("carry untracked file failed ({name}): {error}"),
                }),
            )
        })?;
    }
    Ok(json!({
        "ok": true,
        "files": payload.untracked.len(),
        "appliedFiles": payload.untracked,
        "patchBytes": payload.patch.len(),
    }))
}

async fn relocate(app: &App, id: &str, body: &Value, force: bool) -> Result<Value, String> {
    let carry = body["carry"] == true;
    let target = trimmed(body, "dirId")?;
    let target = target
        .as_str()
        .ok_or_else(|| fail(400, "dirId required (cwd is now owned by the directory)"))?
        .to_owned();
    let current = owner::read_record(app, id).await?;
    if current.is_null() {
        return Err("session not found".into());
    }
    let directory = owner::read_directory(app, &target).await?;
    if directory.is_null() {
        return Err(fail(404, "target directory not found"));
    }
    if directory["id"] == current["dirId"] {
        return Ok(json!({"ok":true,"unchanged":true,"cwd":directory["path"]}));
    }
    if js::serde::truthy(&current["taskBoundTaskId"])
        || js::serde::truthy(&current["workspaceOwnerSessionId"])
        || current["loginFlow"].is_string()
        || matches!(
            current["type"].as_str(),
            Some("aux" | "gateway" | "commander")
        )
    {
        return Err(fail(409, "relocate the owning task or workspace"));
    }
    let terminal = current["kind"] == "terminal";
    let terminal_active = terminal
        && matches!(
            app.terminals.status(id),
            Some(TerminalStatus::Running { .. })
        );
    let live = owner::live(app, id).await;
    if !force && (live["exists"] == true || terminal_active) {
        return Err(refusal(
            409,
            json!({"ok":false,"blocked":true,"reasons":["active"],
            "error":"active session cannot be relocated"}),
        ));
    }
    let (pause, before) = owner::pause_and_wait(
        app,
        id,
        if force {
            owner::PausePolicy::CancelActive
        } else {
            owner::PausePolicy::Disconnected
        },
    )
    .await?;
    if before["busy"] == true && !force {
        return Err(fail(409, "active session cannot be relocated"));
    }
    let terminal_spec = if terminal {
        let mut fresh = current.clone();
        reset_terminal_thread(&mut fresh)?;
        Some(terminal_restart_spec(&fresh)?)
    } else {
        None
    };
    let session_id = id.to_owned();
    let source_dir = owner::read_directory(app, text(&current["dirId"])).await?;
    let table = app.session_records()?;
    let (record, cwd, carried_report) = {
        let old = current.clone();
        let dir = directory.clone();
        let (target_repo, expected, branch, old_tree, carry_payload) = blocking(move || {
            let rows =
                table.read(|tables| tables.sessions.values().cloned().collect::<Vec<_>>())?;
            let old_tree = worktree_disposal_with_carry(&source_dir, &old, &rows, force, carry)?;
            let carry_payload = if carry {
                match old_tree.as_ref() {
                    Some((_, src_path, _)) if src_path.is_dir() => {
                        let payload = collect_carry_payload(src_path)?;
                        payload.has_content().then_some(payload)
                    }
                    _ => None,
                }
            } else {
                None
            };
            let (repo, path, branch, _) = checkout(&dir, &session_id)?;
            Ok((repo, path, branch, old_tree, carry_payload))
        })
        .await?;
        let cwd = directory_list::create_worktree(&target_repo, id, text(&directory["baseBranch"]))
            .await?;
        if cwd != expected {
            return Err("workspace_identity_conflict".into());
        }
        let carried_report = if let Some(payload) = carry_payload {
            let apply_cwd = cwd.clone();
            let rollback_repo = target_repo.clone();
            let rollback_cwd = cwd.clone();
            let rollback_branch = branch.clone();
            match blocking(move || apply_carry_payload(&apply_cwd, &payload)).await {
                Ok(report) => report,
                Err(error) => {
                    let _ = blocking(move || {
                        remove_checkout(&rollback_repo, &rollback_cwd, &rollback_branch, true)
                    })
                    .await;
                    return Err(error);
                }
            }
        } else {
            Value::Null
        };
        if terminal {
            stop_terminal(app, id).await?;
        }
        let old_tree = old_tree.filter(|(repo, _, _)| repo != &target_repo);
        let retired = old_tree.as_ref().map(|(repo, path, branch)| {
            json!({"workspaceRepository":repo,"worktreePath":path,"branch":branch})
        });
        let retired_to_save = retired.clone();
        let edit_cwd = cwd.clone();
        let dir_id = directory["id"].clone();
        let edit_branch = branch.clone();
        let updated = match owner::change_paused(app, id, &pause, move |row, busy| {
            if busy {
                return Err("session is still active".into());
            }
            if row["worktreePath"] != current["worktreePath"] || row["dirId"] != current["dirId"] {
                return Err("SESSION_REVISION_CONFLICT".into());
            }
            row["worktreePath"] = json!(edit_cwd);
            row["workspaceState"] = json!("awake");
            row["branch"] = json!(edit_branch);
            row["dirId"] = dir_id;
            row["workspaceBaseCommit"] = Value::Null;
            row["workspaceId"] = Value::Null;
            if let Some(retired) = retired_to_save {
                row["retiredWorktrees"] = json!([retired]);
            }
            row["cliSessionId"] = Value::Null;
            row.as_object_mut()
                .ok_or("invalid session record")?
                .remove("_streamSessionId");
            Ok(())
        })
        .await
        {
            Ok(updated) => updated,
            Err(error) => {
                let rollback_repo = target_repo.clone();
                let rollback_cwd = cwd.clone();
                let rollback_branch = branch.clone();
                let _ = blocking(move || {
                    remove_checkout(&rollback_repo, &rollback_cwd, &rollback_branch, true)
                })
                .await;
                return Err(error);
            }
        };
        if let Some((repo, path, branch)) = old_tree {
            let remove_force = force || carry;
            let cleanup = blocking(move || {
                if force {
                    backup_worktree(&repo, &path, &branch)?;
                }
                remove_checkout(&repo, &path, &branch, remove_force)
            })
            .await;
            if let Err(error) = cleanup {
                eprintln!(
                    "[multicc-gateway] relocated session {id} source cleanup failed: {error}"
                );
                return Err(refusal(
                    409,
                    json!({"ok":false,"relocated":true,"cwd":cwd,
                    "code":"relocate_cleanup_pending","error":"session relocated, source checkout cleanup pending"}),
                ));
            }
            owner::change_paused(app, id, &pause, move |row, _| {
                if row["retiredWorktrees"]
                    .as_array()
                    .is_some_and(|worktrees| worktrees.as_slice() == retired.as_slice())
                {
                    row.as_object_mut()
                        .ok_or("invalid session record")?
                        .remove("retiredWorktrees");
                }
                Ok(())
            })
            .await?;
        }
        (updated, cwd, carried_report)
    };
    if let Some(spec) = terminal_spec {
        start_terminal_at(app, id, spec, &cwd).await?;
    }
    Ok(
        json!({"ok":true,"dirId":record["dirId"],"cwd":cwd,"worktreePath":record["worktreePath"],
        "branch":record["branch"],"forced":force,"carried":carried_report}),
    )
}

async fn liveness(app: &App, id: &str) -> Result<Value, String> {
    if owner::read_record(app, id).await?.is_null() {
        return Err("session not found".into());
    }
    let live = owner::live(app, id).await;
    let at = super::super::now_ms();
    let streaming = live["streaming"] == true;
    let busy = live["working"] == true || streaming;
    let last = live["lastActivity"].as_i64();
    let age = last.map(|last| at.saturating_sub(last));
    let (state, reason) = if busy {
        ("working", "in_flight")
    } else if age.is_some_and(|ms| ms <= 600_000) {
        ("idle", "recent_activity")
    } else {
        ("idle", "no_recent_activity")
    };
    let silent = age.filter(|_| busy);
    Ok(
        json!({"state":state,"reason":reason,"at":at,"isStreaming":streaming,"busy":busy,
        "lastStreamAt":last,"silentMs":silent,"heartbeatSilentMs":silent,"probe":null}),
    )
}

async fn notes(app: &App, id: &str, route: Route, body: &Value) -> Result<Value, String> {
    let source = owner::read_record(app, id).await?;
    if source.is_null() {
        return Err("session not found".into());
    }
    let id = id.to_owned();
    let root = app.data_root.clone();
    if route == Route::NotesListGet {
        return blocking(move || {
            docs_memory_routes::notes::notes_for(&root, &id).map(Value::Array)
        })
        .await;
    }
    let to = trimmed(body, "toSessionId")?;
    let message = trimmed(body, "body")?;
    let (Some(to), Some(message)) = (to.as_str(), message.as_str()) else {
        return Err(fail(400, "toSessionId 和 body 必填"));
    };
    let message = JsString::from(message)
        .truncate_units(4000)
        .to_string_lossy();
    let to = to.to_owned();
    let workspace = app.workspace_stream.clone();
    let (note, pending) = owner::write_records(app, move |records| {
        let (source, target) = records.read(|tables| {
            (
                tables
                    .sessions
                    .get(&JsString::from(id.as_str()))
                    .map_or(Value::Null, js::to_serde),
                tables
                    .sessions
                    .get(&JsString::from(to.as_str()))
                    .map_or(Value::Null, js::to_serde),
            )
        })?;
        if source.is_null() || source["taskExecutionSlot"] == true {
            return Err("session not found".into());
        }
        if target.is_null() || target["taskExecutionSlot"] == true {
            return Err(fail(404, "target session not found"));
        }
        if source["dirId"] != target["dirId"] {
            return Err(fail(400, "只能给同一目录下的会话留言"));
        }
        docs_memory_routes::notes::create_note(&workspace, &root, &source, &target, &message)
    })
    .await?;
    if let Some(target) = note["toSessionId"].as_str() {
        owner::publish(
            app,
            target,
            json!({"type":"note_pending","sessionId":target,"count":pending}),
        );
    }
    Ok(note)
}

async fn fork(app: &App, id: &str, body: &Value) -> Result<Value, String> {
    let source = owner::read_record(app, id).await?;
    if source.is_null() {
        return Err("session not found".into());
    }
    if matches!(source["type"].as_str(), Some("aux" | "gateway")) {
        return Err(fail(400, "system session cannot be forked"));
    }
    let configuration = match body["configurationSessionId"].as_str() {
        Some(other) => owner::read_record(app, other).await?,
        None => source.clone(),
    };
    if configuration["kind"] != "chat"
        || configuration["dirId"] != source["dirId"]
        || configuration["taskExecutionSlot"] == true
        || matches!(configuration["type"].as_str(), Some("aux" | "gateway"))
    {
        return Err(fail(400, "invalid fork configuration session"));
    }
    let mut history = owner::read_history(app, id).await?;
    let at = body["atMessageId"].as_str().filter(|s| !s.is_empty());
    if let Some(at) = at {
        let index = history
            .iter()
            .position(|row| row.get("id") == Some(&V::from(at)))
            .ok_or_else(|| fail(400, "atMessageId not found in history"))?;
        history.truncate(index + 1);
    }
    let checkpoint = cli_switch::checkpoint(&V::object(vec![
        ("session", js::from_serde(&source)),
        ("history", V::Array(history.clone())),
        (
            "maxMessages",
            V::Number(cli_switch::DEFAULT_CHECKPOINT_MAX_MESSAGES),
        ),
        (
            "maxChars",
            V::Number(cli_switch::DEFAULT_CHECKPOINT_MAX_CHARS),
        ),
    ]))?;
    let at_ts = history
        .last()
        .and_then(|row| row.get("ts"))
        .cloned()
        .unwrap_or(V::Null);
    for row in &mut history {
        let inherited = V::object(vec![
            ("sessionId", V::from(id)),
            ("messageId", row.get("id").cloned().unwrap_or(V::Null)),
            ("taskId", row.get("taskId").cloned().unwrap_or(V::Null)),
            ("taskName", row.get("taskName").cloned().unwrap_or(V::Null)),
        ]);
        if let V::Object(fields) = row {
            fields.retain(|(key, _)| key != "taskId" && key != "taskName");
        }
        multicc_core::quota_guard::set(row, "inherited", V::Bool(true));
        multicc_core::quota_guard::set(row, "inheritedFrom", inherited);
    }
    history.insert(
        0,
        js::from_serde(&json!({
            "id":random_id::prefixed_id("m").map_err(|e| e.to_string())?,
            "role":"system","ts":super::super::now_ms(),
            "content":format!("Forked from session {id} at message {}.", at.unwrap_or("latest")),
            "forkedFrom":{"sessionId":id,"atMessageId":at,"atTs":js::to_serde(&at_ts)}
        })),
    );
    let mut input = json!({"cli":configuration["cli"],"kind":"chat",
        "pendingCliHandoff":{
            "id":random_id::prefixed_id("fork").map_err(|e| e.to_string())?,
            "fromCli":source["cli"],"toCli":configuration["cli"],"status":"pending",
            "createdAt":iso_timestamp_now(),"reusedTarget":false,"checkpoint":js::to_serde(&checkpoint),
        }
    });
    for key in CONFIG_FIELDS {
        if let Some(value) = configuration.get(key) {
            input[key] = value.clone();
        }
    }
    if let Some(accounts) = configuration.get("cliAccounts") {
        input["cliAccounts"] = accounts.clone();
    }
    input["label"] = trimmed(body, "label")?;
    if input["label"].is_null() {
        input["label"] = json!(format!("{} · fork", source["label"].as_str().unwrap_or(id)));
    }
    let dir = text(&source["dirId"]);
    let memory_from = (body["includeMemory"] != false)
        .then(|| memory_root(app).join(dir).join("sessions").join(id));
    let fork = ForkSeed {
        history,
        memory_from,
    };
    let (record, _) = create_record(app, dir, input, false, Some(fork)).await?;
    Ok(
        json!({"ok":true,"id":record["id"],"session":record,"url":format!("/?id={}",text(&record["id"]))}),
    )
}

fn safe_bundle_memory_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('.')
        && !name.contains(['/', '\\', '\0'])
        && !name.contains("..")
}

pub(super) struct ExportedBundle {
    pub(super) envelope: Value,
    pub(super) exported_at: String,
    pub(super) cli: String,
    pub(super) message_count: usize,
    pub(super) memory_file_count: usize,
    pub(super) scope_counts: Map<String, Value>,
    pub(super) skill_count: usize,
    pub(super) asset_count: usize,
    pub(super) asset_bytes: u64,
    pub(super) include_context: bool,
    pub(super) has_git_bundle: bool,
    pub(super) git_note: Option<String>,
    pub(super) extra_zip_entries: Vec<multicc_core::handoff_zip::ZipInputEntry>,
}

pub(super) async fn export_bundle_full(
    app: &App,
    id: &str,
    query: &Value,
    for_zip: bool,
) -> Result<ExportedBundle, String> {
    use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
    use multicc_core::handoff_env;

    owner::check_id(id)?;
    let session = owner::read_record(app, id).await?;
    if session.is_null() {
        return Err(fail(404, "session not found"));
    }
    if matches!(session["type"].as_str(), Some("aux" | "gateway")) {
        return Err(fail(400, "system session cannot be bundled"));
    }
    let passphrase = query["passphrase"].as_str().unwrap_or("");
    if passphrase.chars().count() < 6 {
        return Err(fail(
            400,
            "passphrase required (≥6 chars) — use ?passphrase=...",
        ));
    }

    let opts = super::zip_bundle::parse_export_options(query);
    let all_messages: Vec<Value> = owner::read_history(app, id)
        .await
        .unwrap_or_default()
        .iter()
        .map(js::to_serde)
        .collect();
    let carried_messages = if opts.include_context {
        all_messages.clone()
    } else {
        Vec::new()
    };
    let message_count = carried_messages.len();

    let dir_id = text(&session["dirId"]).to_owned();
    let directory = if dir_id.is_empty() {
        Value::Null
    } else {
        owner::read_directory(app, &dir_id)
            .await
            .unwrap_or(Value::Null)
    };
    let mem_root = memory_root(app);
    let home_dir = app.home_dir.clone();
    let package_root = app.package_root.clone();
    let passphrase_owned = passphrase.to_owned();
    let session_id_owned = id.to_owned();
    let cli = session["cli"].as_str().unwrap_or("claude").to_owned();
    let cli_inner = cli.clone();
    let task_id = session["taskBoundTaskId"]
        .as_str()
        .or_else(|| session["taskState"]["taskId"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let branch = session["branch"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let worktree_path = session["worktreePath"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let dir_path = directory["path"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let dir_name = directory["name"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let base_branch = directory["baseBranch"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let exported_at = iso_timestamp_now();
    let exported_at_inner = exported_at.clone();
    let include_context = opts.include_context;
    let include_git = opts.include_git;
    let env_scopes: Vec<String> = if include_context {
        opts.scopes
    } else {
        opts.scopes
            .into_iter()
            .filter(|scope| scope != "session")
            .collect()
    };
    let skills_mode = opts.skills_mode;
    let explicit_skills = opts.explicit_skills;

    let session_meta = json!({
        "id": session["id"],
        "dirId": session["dirId"],
        "label": session["label"],
        "cli": session["cli"],
        "kind": session["kind"],
        "model": session["model"],
        "effort": session["effort"],
        "agent": session["agent"],
        "rolePrompt": session["rolePrompt"],
        "claudeWorkflow": session["claudeWorkflow"],
        "preferSubtasks": session["preferSubtasks"],
        "branch": session["branch"],
        "worktreePath": session["worktreePath"],
        "createdAt": session["createdAt"],
    });

    let built = blocking(move || {
        let limits = handoff_env::Limits {
            builtin: super::zip_bundle::load_builtin_rule_text(&package_root),
            ..handoff_env::Limits::default()
        };

        // 1) Multi-scope memory waterfall.
        let memory_scopes = super::zip_bundle::collect_memory_waterfall(
            &mem_root,
            &dir_id,
            &session_id_owned,
            &cli_inner,
            task_id.as_deref(),
            &env_scopes,
            &limits,
        );
        let memory_files = memory_scopes
            .get("session")
            .and_then(|s| s.get("files"))
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let memory_file_count = memory_files.len();
        let scope_counts = super::zip_bundle::scope_file_counts(&memory_scopes);

        // 2) Referenced local assets from chat messages.
        let all_messages_val = Value::Array(all_messages);
        let assets = if include_context {
            handoff_env::collect_assets(&all_messages_val, &std::env::temp_dir(), &limits)
        } else {
            json!({ "files": [], "skipped": [], "totalBytes": 0, "truncated": false })
        };

        // 3) Referenced skills from installed inventory.
        let mut project_roots: Vec<PathBuf> = Vec::new();
        if let Some(p) = dir_path.as_ref() {
            project_roots.push(p.clone());
        }
        if let Some(wt) = worktree_path.as_ref() {
            if !project_roots.contains(wt) {
                project_roots.push(wt.clone());
            }
        }
        let skills = super::zip_bundle::collect_referenced_skills(
            &home_dir,
            &package_root,
            &project_roots,
            &memory_scopes,
            &all_messages_val,
            &skills_mode,
            &explicit_skills,
            &limits,
        );

        // 4) Git bundle of commits unique to this session worktree.
        let (git_export, git_note) = if !include_git {
            (None, "git payload skipped by request (?git=0)".to_owned())
        } else if let Some(wt) = worktree_path.as_deref() {
            super::zip_bundle::try_create_git_bundle(wt, branch.as_deref(), base_branch.as_deref())
        } else {
            (
                None,
                "no worktree/branch on disk — bundle has no git payload".to_owned(),
            )
        };
        let has_git_bundle = git_export.is_some();

        // 5) Context dependencies (repo remote, branch, CLAUDE.md / AGENTS.md).
        let repo_remote =
            super::zip_bundle::read_repo_remote(dir_path.as_deref().or(worktree_path.as_deref()));
        let project_docs =
            super::zip_bundle::read_project_docs(worktree_path.as_deref().or(dir_path.as_deref()));
        let context_deps = json!({
            "dirName": dir_name,
            "dirPath": dir_path.as_ref().map(|p| p.to_string_lossy().into_owned()),
            "baseBranch": base_branch,
            "repoRemote": repo_remote,
            "projectDocs": project_docs,
        });
        let layers = json!({
            "env": true,
            "context": include_context,
            "code": has_git_bundle,
        });

        let skill_count = skills.len();
        let (asset_count, asset_bytes, extra_zip_entries, bundle_payload) = if for_zip {
            let git_bytes = git_export.as_deref();
            let (zip_skills, zip_assets, git_bundle_zip, extra_entries) =
                super::zip_bundle::prepare_zip_references(
                    &skills,
                    &assets,
                    git_bytes,
                    Some(git_note.as_str()),
                );
            let a_count = zip_assets["files"].as_array().map(Vec::len).unwrap_or(0);
            let a_bytes = zip_assets["totalBytes"].as_u64().unwrap_or(0);
            let payload = json!({
                "v": 3,
                "version": 1,
                "exportedAt": exported_at_inner,
                "meta": session_meta,
                "sessionMeta": session_meta,
                "messages": carried_messages,
                "memoryFiles": memory_files,
                "memoryScopes": memory_scopes,
                "skills": zip_skills,
                "assets": zip_assets,
                "contextDeps": context_deps,
                "layers": layers,
                "gitBundleZip": git_bundle_zip,
                "gitBundleNote": git_note,
            });
            (a_count, a_bytes, extra_entries, payload)
        } else {
            let a_count = assets["files"].as_array().map(Vec::len).unwrap_or(0);
            let a_bytes = assets["totalBytes"].as_u64().unwrap_or(0);
            let git_b64 = git_export.as_deref().map(|g| B64.encode(g));
            let payload = json!({
                "v": 2,
                "version": 1,
                "exportedAt": exported_at_inner,
                "meta": session_meta,
                "sessionMeta": session_meta,
                "messages": carried_messages,
                "memoryFiles": memory_files,
                "memoryScopes": memory_scopes,
                "skills": skills,
                "assets": assets,
                "contextDeps": context_deps,
                "layers": layers,
                "gitBundleB64": git_b64,
                "gitBundleNote": git_note,
            });
            (a_count, a_bytes, Vec::new(), payload)
        };

        let counts = json!({
            "messages": message_count,
            "memoryFiles": memory_file_count,
            "scopes": scope_counts,
            "skills": skill_count,
            "assets": asset_count,
            "assetBytes": asset_bytes,
        });
        let envelope = super::zip_bundle::seal_bundle_envelope(
            &passphrase_owned,
            &session_id_owned,
            &bundle_payload,
            Some(counts),
        )?;

        Ok((
            envelope,
            memory_file_count,
            scope_counts,
            skill_count,
            asset_count,
            asset_bytes,
            has_git_bundle,
            Some(git_note),
            extra_zip_entries,
        ))
    })
    .await?;

    let (
        envelope,
        memory_file_count,
        scope_counts,
        skill_count,
        asset_count,
        asset_bytes,
        has_git_bundle,
        git_note,
        extra_zip_entries,
    ) = built;

    Ok(ExportedBundle {
        envelope,
        exported_at,
        cli,
        message_count,
        memory_file_count,
        scope_counts,
        skill_count,
        asset_count,
        asset_bytes,
        include_context,
        has_git_bundle,
        git_note,
        extra_zip_entries,
    })
}

async fn export_bundle(app: &App, id: &str, query: &Value) -> Result<Value, String> {
    export_bundle_full(app, id, query, false)
        .await
        .map(|bundle| bundle.envelope)
}

pub(super) async fn import_bundle(app: &App, body: &Value) -> Result<Value, String> {
    import_bundle_with_zip(app, body, None).await
}

pub(super) async fn import_bundle_with_zip(
    app: &App,
    body: &Value,
    zip_entries: Option<std::collections::HashMap<String, Vec<u8>>>,
) -> Result<Value, String> {
    use base64::{engine::general_purpose::STANDARD as B64, Engine as _};

    let salt_b64 = body["salt"].as_str().unwrap_or("");
    let iv_b64 = body["iv"].as_str().unwrap_or("");
    let ct_b64 = body["ct"].as_str().unwrap_or("");
    let tag_b64 = body["tag"].as_str().unwrap_or("");
    if salt_b64.is_empty() || iv_b64.is_empty() || ct_b64.is_empty() || tag_b64.is_empty() {
        return Err(fail(400, "missing bundle fields (salt/iv/ct/tag)"));
    }
    let passphrase = body["passphrase"].as_str().unwrap_or("");
    if passphrase.is_empty() {
        return Err(fail(400, "passphrase required"));
    }
    let salt = B64
        .decode(salt_b64)
        .map_err(|_| fail(400, "invalid bundle salt"))?;
    let iv_vec = B64
        .decode(iv_b64)
        .map_err(|_| fail(400, "invalid bundle iv"))?;
    let ct = B64
        .decode(ct_b64)
        .map_err(|_| fail(400, "invalid bundle ct"))?;
    let tag_vec = B64
        .decode(tag_b64)
        .map_err(|_| fail(400, "invalid bundle tag"))?;
    let iv: [u8; 12] = iv_vec
        .try_into()
        .map_err(|_| fail(400, "invalid bundle iv length"))?;
    let tag: [u8; 16] = tag_vec
        .try_into()
        .map_err(|_| fail(400, "invalid bundle tag length"))?;

    let passphrase_owned = passphrase.to_owned();
    let (payload, git_bundle_bytes): (Value, Option<Vec<u8>>) = blocking(move || {
        let plain =
            multicc_core::session_bundle::open(passphrase_owned.as_bytes(), &salt, iv, ct, tag)
                .map_err(|_| fail(400, "decrypt failed: wrong passphrase or corrupted bundle"))?;
        let mut parsed = serde_json::from_slice::<Value>(&plain)
            .map_err(|_| fail(400, "invalid decrypted bundle payload"))?;
        let git_bytes = match zip_entries.as_ref() {
            Some(entries) => super::zip_bundle::rehydrate_zip_payload(&mut parsed, entries),
            None => parsed
                .get("gitBundleB64")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .and_then(|b64| B64.decode(b64).ok())
                .filter(|b| !b.is_empty()),
        };
        Ok((parsed, git_bytes))
    })
    .await?;

    let meta = payload
        .get("sessionMeta")
        .or_else(|| payload.get("meta"))
        .cloned()
        .unwrap_or_else(|| json!({}));
    let target_session_id = body["targetSessionId"]
        .as_str()
        .map(js::js_trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let env_only = body["envOnly"] == true
        || body["envOnly"] == 1
        || body["envOnly"].as_str() == Some("1")
        || body["envOnly"].as_str() == Some("true");
    let label_override = body["label"]
        .as_str()
        .map(js::js_trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let target_provider = body
        .get("targetProviderId")
        .and_then(Value::as_str)
        .map(js::js_trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let requested_dir_id = body["dirId"]
        .as_str()
        .map(js::js_trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let (mode, target_record): (&str, Option<Value>) = if env_only {
        ("env", None)
    } else if let Some(target_id) = target_session_id {
        owner::check_id(&target_id)?;
        let existing = owner::read_record(app, &target_id).await?;
        if existing.is_null() {
            return Err(fail(404, "session not found"));
        }
        if matches!(existing["type"].as_str(), Some("aux" | "gateway")) {
            return Err(fail(400, "system session cannot receive an import"));
        }
        ("merge", Some(existing))
    } else {
        let dir_id = requested_dir_id
            .as_deref()
            .ok_or_else(|| fail(400, "dirId is required when creating an imported session"))?;
        let records = app.session_records()?;
        let dir_key = JsString::from(dir_id);
        let dir_exists = blocking(move || Ok(records.directory(&dir_key)?.is_some())).await?;
        if !dir_exists {
            return Err(fail(404, "target directory not found"));
        }
        let label = label_override.unwrap_or_else(|| {
            meta["label"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(|l| format!("{l} · imported"))
                .unwrap_or_else(|| "imported".to_owned())
        });
        let mut create_input = json!({
            "cli": meta["cli"].as_str().filter(|s| !s.is_empty()).unwrap_or("claude"),
            "kind": "chat",
            "label": label,
        });
        for key in [
            "model",
            "effort",
            "agent",
            "rolePrompt",
            "claudeWorkflow",
            "preferSubtasks",
        ] {
            if let Some(val) = meta.get(key).filter(|v| !v.is_null()) {
                create_input[key] = val.clone();
            }
        }
        if let Some(provider) = target_provider {
            create_input["provider"] = json!(provider);
        }
        let (record, _) = create_record(app, dir_id, create_input, true, None).await?;
        ("create", Some(record))
    };

    let session_id = target_record
        .as_ref()
        .and_then(|r| r["id"].as_str().map(str::to_owned));
    let target_dir_id = target_record
        .as_ref()
        .and_then(|r| r["dirId"].as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or(requested_dir_id);
    let target_directory = match target_dir_id.as_deref() {
        Some(dir_id) => owner::read_directory(app, dir_id)
            .await
            .unwrap_or(Value::Null),
        None => Value::Null,
    };
    let target_dir_path = target_directory["path"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let target_worktree_path = target_record
        .as_ref()
        .and_then(|r| r["worktreePath"].as_str())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let root = app.data_root.clone();
    let mem_base = memory_root(app);
    let agents_skills_dir = app.home_dir.join(".agents").join("skills");
    let merge_mode = mode == "merge";
    let sid_opt = session_id.clone();
    let dir_id_opt = target_dir_id.clone();

    let (
        messages_restored,
        written_memory_files,
        memory_scopes_report,
        skill_results,
        assets_restored,
        assets_skipped,
        assets_bytes,
        git_outcome,
    ) = blocking(move || {
        let cli = meta["cli"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("claude");
        let session_mem_dir = match (dir_id_opt.as_deref(), sid_opt.as_deref()) {
            (Some(d), Some(s)) if !d.is_empty() && !s.is_empty() => {
                Some(mem_base.join(d).join("sessions").join(s))
            }
            _ => None,
        };
        let provenance = json!({
            "sessionId": meta["id"],
            "label": meta["label"],
            "cli": cli,
            "exportedAt": payload["exportedAt"],
        });

        // 1) Multi-scope memory restore (machine / cli / shared / project / task).
        let mut memory_scopes_report = match payload.get("memoryScopes") {
            Some(scopes) if scopes.is_object() => super::zip_bundle::restore_memory_scopes_to_disk(
                scopes,
                &mem_base,
                dir_id_opt.as_deref(),
                session_mem_dir.as_deref(),
                cli,
                &provenance,
            ),
            _ => json!({}),
        };

        // 2) Skills restore (non-clobber into ~/.agents/skills).
        let skill_results = match payload.get("skills") {
            Some(skills) => super::zip_bundle::restore_handoff_skills(skills, &agents_skills_dir),
            None => json!([]),
        };

        // 3) Session-scoped context: session memory files, assets, chat history, git.bundle, HANDOFF.md.
        let mut restored_msgs = 0usize;
        let mut written_session_files: Vec<String> = Vec::new();
        let mut asset_mapping = json!([]);
        let mut assets_restored = 0usize;
        let mut assets_skipped = 0usize;
        let mut assets_bytes = 0u64;

        let git_outcome = if let Some(sid) = sid_opt.as_deref() {
            // 3a) Session memoryFiles (supports v1 flat map + v2/v3 memoryScopes.session.files object or array).
            let mut raw_memory = payload["memoryFiles"]
                .as_object()
                .cloned()
                .unwrap_or_default();
            if raw_memory.is_empty() {
                if let Some(scope_files) = payload
                    .get("memoryScopes")
                    .and_then(|s| s.get("session"))
                    .and_then(|s| s.get("files"))
                {
                    if let Some(obj) = scope_files.as_object() {
                        for (name, content) in obj {
                            if content.is_string() {
                                raw_memory.insert(name.clone(), content.clone());
                            }
                        }
                    } else if let Some(arr) = scope_files.as_array() {
                        for item in arr {
                            if let (Some(name), Some(content)) = (
                                item.get("name").and_then(Value::as_str),
                                item.get("content").and_then(Value::as_str),
                            ) {
                                raw_memory
                                    .insert(name.to_owned(), Value::String(content.to_owned()));
                            }
                        }
                    }
                }
            }
            if !raw_memory.is_empty() {
                if let Some(target_dir) = session_mem_dir.as_deref() {
                    std::fs::create_dir_all(target_dir).map_err(|e| e.to_string())?;
                    for (name, content) in raw_memory {
                        if !safe_bundle_memory_name(&name) {
                            continue;
                        }
                        let Some(text_content) = content.as_str() else {
                            continue;
                        };
                        multicc_core::state_file::write_text_atomic(
                            &target_dir.join(&name),
                            text_content,
                            0o600,
                            0o700,
                        )
                        .map_err(|e| e.to_string())?;
                        written_session_files.push(name);
                    }
                }
            }
            if !written_session_files.is_empty() {
                if let Some(report_obj) = memory_scopes_report.as_object_mut() {
                    report_obj.insert(
                        "session".to_owned(),
                        json!({
                            "written": written_session_files,
                            "skipped": [],
                        }),
                    );
                }
            }

            // 3b) Assets extraction with path-traversal protection.
            if let Some(assets) = payload.get("assets") {
                let extracted =
                    super::zip_bundle::restore_handoff_assets(assets, &std::env::temp_dir());
                asset_mapping = extracted.mapping;
                assets_restored = extracted.restored;
                assets_skipped = extracted.skipped;
                assets_bytes = extracted.bytes;
            }

            // 3c) Chat history restoration with task-stamp stripping and asset path rewriting.
            let raw_messages = payload
                .get("messages")
                .and_then(Value::as_array)
                .or_else(|| {
                    payload
                        .get("context")
                        .and_then(|c| c.get("messages"))
                        .and_then(Value::as_array)
                })
                .cloned()
                .unwrap_or_default();
            if !raw_messages.is_empty() {
                let history_root = root.join("chat_history");
                let transcript = chat_history_file::transcript_path(&history_root, sid);
                let mut rows: Vec<V> = if transcript.is_file() {
                    let existing_bytes = std::fs::read(&transcript).unwrap_or_default();
                    let text_raw = String::from_utf8_lossy(&existing_bytes);
                    text_raw
                        .lines()
                        .filter(|line| !line.trim().is_empty())
                        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                        .map(|v| js::from_serde(&v))
                        .collect()
                } else {
                    Vec::new()
                };
                let has_mapping = asset_mapping.as_array().is_some_and(|a| !a.is_empty());
                for msg in raw_messages {
                    if msg.is_object() {
                        let mut clean =
                            super::zip_bundle::strip_source_task_stamps(&msg, merge_mode);
                        if has_mapping {
                            if let Some(content) = clean.get("content").and_then(Value::as_str) {
                                let rewritten =
                                    multicc_core::handoff_env::rewrite(content, &asset_mapping);
                                clean["content"] = Value::String(rewritten);
                            }
                        }
                        rows.push(js::from_serde(&clean));
                        restored_msgs += 1;
                    }
                }
                if restored_msgs > 0 {
                    let (encoded, _) = chat_history_file::encode_rows(&rows);
                    multicc_core::state_file::write_bytes_atomic(
                        &transcript,
                        &encoded,
                        0o600,
                        0o700,
                    )
                    .map_err(|e| e.to_string())?;
                }
            }

            // 3d) Git bundle replay (clean worktree + same repository check).
            let outcome = if let Some(bundle_bytes) = git_bundle_bytes.as_deref() {
                let src_branch = meta["branch"].as_str().filter(|s| !s.is_empty());
                let src_remote = payload
                    .get("contextDeps")
                    .and_then(|c| c.get("repoRemote"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty());
                match target_worktree_path.as_deref() {
                    Some(wt) => super::zip_bundle::restore_git_bundle(
                        wt,
                        bundle_bytes,
                        src_branch,
                        src_remote,
                        target_dir_path.as_deref(),
                    ),
                    None => super::zip_bundle::GitRestoreOutcome {
                        restored: false,
                        git_ref: None,
                        git_branch: None,
                        note: Some(
                            "target session has no worktree/branch — the code layer was not applied"
                                .to_owned(),
                        ),
                    },
                }
            } else {
                let note = payload
                    .get("gitBundleNote")
                    .and_then(Value::as_str)
                    .or_else(|| {
                        payload
                            .get("gitBundleZip")
                            .and_then(|g| g.get("note"))
                            .and_then(Value::as_str)
                    })
                    .unwrap_or("no git payload in bundle")
                    .to_owned();
                super::zip_bundle::GitRestoreOutcome {
                    restored: false,
                    git_ref: None,
                    git_branch: None,
                    note: Some(note),
                }
            };

            // 3e) Generate HANDOFF.md inside the session memory folder.
            if let Some(target_dir) = session_mem_dir.as_deref() {
                let mut doc_payload = payload.clone();
                if doc_payload.get("sessionMeta").is_none() {
                    doc_payload["sessionMeta"] = meta.clone();
                }
                let doc = multicc_core::handoff_env::render(&json!({
                    "payload": doc_payload,
                    "memoryReport": memory_scopes_report,
                    "skillResults": skill_results,
                    "assetMapping": asset_mapping,
                    "gitNote": outcome.note,
                }));
                let _ = std::fs::create_dir_all(target_dir);
                let _ = multicc_core::state_file::write_text_atomic(
                    &target_dir.join("HANDOFF.md"),
                    &doc,
                    0o600,
                    0o700,
                );
            }

            outcome
        } else {
            super::zip_bundle::GitRestoreOutcome {
                restored: false,
                git_ref: None,
                git_branch: None,
                note: Some("environment-only import — the code layer was not applied".to_owned()),
            }
        };

        Ok((
            restored_msgs,
            written_session_files,
            memory_scopes_report,
            skill_results,
            assets_restored,
            assets_skipped,
            assets_bytes,
            git_outcome,
        ))
    })
    .await?;

    let memory_files_restored = written_memory_files.len();
    let mut restored_obj = json!({
        "messages": messages_restored,
        "memoryFiles": memory_files_restored,
        "memoryScopes": memory_scopes_report,
        "skills": skill_results,
        "assets": {
            "restored": assets_restored,
            "skipped": assets_skipped,
            "bytes": assets_bytes,
        },
        "gitRestored": git_outcome.restored,
        "gitNote": git_outcome.note,
    });
    if let Some(ref git_ref) = git_outcome.git_ref {
        restored_obj["gitRef"] = json!(git_ref);
    }
    if let Some(ref git_branch) = git_outcome.git_branch {
        restored_obj["gitBranch"] = json!(git_branch);
    }

    let mut response = json!({
        "ok": true,
        "mode": mode,
        "sessionId": session_id,
        "messagesRestored": messages_restored,
        "memoryFilesRestored": memory_files_restored,
        "gitRestored": git_outcome.restored,
        "restored": restored_obj,
    });
    if let Some(ref git_ref) = git_outcome.git_ref {
        response["gitRef"] = json!(git_ref);
    }
    if let Some(ref git_branch) = git_outcome.git_branch {
        response["gitBranch"] = json!(git_branch);
    }
    if let Some(mut session) = target_record {
        if let Some(map) = session.as_object_mut() {
            map.remove("creationRequestHash");
        }
        response["session"] = session;
    }
    Ok(response)
}

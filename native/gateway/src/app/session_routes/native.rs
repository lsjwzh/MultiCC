use std::{
    path::{Path, PathBuf},
    process::Stdio,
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

use super::super::docs_memory_routes;
use super::{express, App, RequestCtx, Route, TaskSessionBinding};
use crate::app::directory_list;
use crate::terminal::TerminalStatus;
use crate::ws_chat_native::lifecycle as owner;

mod bundle;
mod task_binding;
mod terminal;
mod workspace_recovery;

use bundle::export_bundle;
pub(super) use bundle::{export_bundle_full, import_bundle, import_bundle_with_zip};
pub(crate) use task_binding::destroy_task_session;
pub(super) use task_binding::{allocate_task_session, change_task_binding};
use terminal::vendor_terminal;
pub(super) use terminal::{
    attach_or_start_terminal, open_codebuddy_login_terminal, open_login_terminal,
    prepare_terminal_restart, restart_managed_terminal, restart_terminal,
};
use workspace_recovery::relocate;
pub(super) use workspace_recovery::{
    commit_workspace_recovery, prepare_terminal_workspace, restore_session_workspace,
};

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
    if result.is_ok()
        && matches!(
            route,
            Route::DirectorySessionCreatePost
                | Route::ForkPost
                | Route::SessionPatch
                | Route::SessionDelete
                | Route::RelocatePost
                | Route::ImportPost
        )
    {
        let _ = crate::app::air_routes::native::refresh_after_write(app).await;
    }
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
    let name = dir["name"].as_str().unwrap_or("");
    let raw_path = dir["path"].as_str().unwrap_or("");
    if raw_path.is_empty() {
        let err = directory_list::WorkspaceError::directory_path_missing(
            name,
            "",
            "directory path missing",
        );
        return Err(fail(400, &err.message));
    }
    let repo = Path::new(raw_path).canonicalize().map_err(|os_err| {
        let err = if os_err.kind() == std::io::ErrorKind::PermissionDenied {
            directory_list::WorkspaceError::directory_permission_denied(
                name,
                raw_path,
                os_err.to_string(),
            )
        } else {
            directory_list::WorkspaceError::directory_path_missing(
                name,
                raw_path,
                os_err.to_string(),
            )
        };
        fail(400, &err.message)
    })?;
    let path = repo.join(WORKTREE_SUBDIR).join(id);
    let branch = format!("multicc/{id}");
    let base = dir["baseBranch"]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| {
            let err = directory_list::WorkspaceError::base_branch_missing(
                name,
                &repo,
                "",
                "directory base branch missing",
            );
            fail(400, &err.message)
        })?;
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
    if cli == "builtin" && multicc_cli_relay::builtin_routes::use_local(root, home, id)? {
        return Ok(multicc_cli_relay::builtin_routes::source(home, id).is_ok());
    }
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

fn resolve_codex_session_model(
    root: &Path,
    home: &Path,
    record: &Value,
    requested: Option<String>,
) -> Option<String> {
    let id = record["provider"]
        .as_str()
        .filter(|id| !id.trim().is_empty() && *id != "_default_")
        .unwrap_or("codex-official");
    let provider = provider_catalog::lookup(root, home, "codex", id)
        .ok()
        .flatten()?;
    let official = provider["isOfficial"] == true
        || provider["builtinOfficial"] == true
        || provider_catalog::is_official_provider_id("codex", Some(&json!(id)))
        || provider_catalog::official_codex(&provider);
    multicc_core::provider_catalog::resolve_codex_model(home, &provider, official, requested)
}

fn apply_profile(root: &Path, home: &Path, record: &mut Value, body: &Value) -> Result<(), String> {
    apply_profile_with_smart_backfill(root, home, record, body, true)
}

fn apply_profile_with_smart_backfill(
    root: &Path,
    home: &Path,
    record: &mut Value,
    body: &Value,
    backfill_smart: bool,
) -> Result<(), String> {
    let cli = record["cli"].as_str().unwrap_or("claude").to_owned();
    let previous_provider = record["provider"].clone();
    for key in ["claudeWorkflow", "preferSubtasks"] {
        if let Some(value) = body.get(key) {
            // Deferred config writes every CONFIG_FIELDS key into the pending profile, so a
            // record that never set these flags ends up storing `null`. Forks/handoffs then
            // copy that null back in here; treat it as "unset" like the string fields do.
            if value.is_null() {
                if let Some(map) = record.as_object_mut() {
                    map.remove(key);
                }
                continue;
            }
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
            let map = record.as_object_mut().expect("session");
            map.remove("autoProviderLastRoute");
            // 换了线路就不再是「下一轮在旧池子里重判」了；留着只会让新配置
            // 的第一轮平白被挪一档。
            map.remove("smartTierNudge");
        }
        record["provider"] = provider;
        if body.get("providerSelection").is_none() {
            record["providerSelection"] = Value::Null;
        }
    }
    if cli == "builtin" && (body.get("model").is_some() || body.get("provider").is_some()) {
        if previous_provider != record["provider"] && body.get("model").is_none() {
            record["model"] = Value::Null;
        }
        if let Some(id) = record["provider"].as_str() {
            if multicc_cli_relay::builtin_routes::use_local(root, home, id)? {
                multicc_cli_relay::builtin_routes::resolve(
                    root,
                    home,
                    id,
                    record["model"].as_str(),
                )
                .map_err(|error| fail(400, &error))?;
            }
        }
    }
    if cli_capability::name_of(&cli) == "codex" {
        let provider_changed =
            body.get("provider").is_some() && previous_provider != record["provider"];
        let requested = if provider_changed && body.get("model").is_none() {
            None
        } else {
            record["model"].as_str().map(ToOwned::to_owned)
        };
        record["model"] = resolve_codex_session_model(root, home, record, requested)
            .map(Value::String)
            .unwrap_or(Value::Null);
    }
    if let Some(value) = body.get("providerSelection") {
        let selection = if backfill_smart {
            crate::app::run_config_presets::enrich_official_global_smart_selection(
                root, home, value,
            )
        } else {
            value.clone()
        };
        let detail =
            multicc_core::auto_provider_config::normalize_stored_provider_selection_detail(
                &json!({"input":selection,"facts":multicc_core::provider_misc::routing_facts()})
                    .to_string(),
            )
            .and_then(|raw| serde_json::from_str::<Value>(&raw).map_err(|e| e.to_string()))?;
        let next = detail.get("selection").cloned().unwrap_or(Value::Null);
        if next.is_null() && !value.is_null() {
            // 归一化拒绝时带上具体原因（如候选超上限），别让客户端只收到一句
            // 摸不着头脑的 "invalid provider selection"。
            let reason = detail
                .get("error")
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
                .unwrap_or("invalid provider selection");
            return Err(fail(400, reason));
        }
        if !multicc_core::auto_provider_selection_key::same_policy(
            &record["providerSelection"],
            &next,
        ) {
            let map = record.as_object_mut().expect("session");
            map.remove("autoProviderLastRoute");
            map.remove("smartTierNudge");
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
        for lane in ["agy", "codebuddy"] {
            let prev = record["cliAccounts"][lane].clone();
            let next = existing.get(lane).cloned().unwrap_or(Value::Null);
            if prev != next {
                if record["cli"] == lane {
                    record["cliSessionId"] = Value::Null;
                    record["nativePromptLedger"] = Value::Null;
                    record
                        .as_object_mut()
                        .expect("session")
                        .remove("_streamSessionId");
                }
                if let Some(state) = record
                    .get_mut("cliStates")
                    .and_then(Value::as_object_mut)
                    .and_then(|states| states.get_mut(lane))
                    .and_then(Value::as_object_mut)
                {
                    state.insert("cliSessionId".into(), Value::Null);
                    state.insert("streamSessionId".into(), Value::Null);
                }
            }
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
    // 一次性升/降档提示：「up」/「down」/null（或空串）取消。它不是配置字段，
    // 不进 pendingConfiguration —— 用户要的是下一轮立刻重判一次。
    if let Some(value) = body.get("smartTierNudge") {
        let dir = match value {
            Value::Null => None,
            Value::String(text) if text.trim().is_empty() => None,
            Value::String(text) => {
                let dir = text.trim().to_ascii_lowercase();
                if !matches!(dir.as_str(), "up" | "down") {
                    return Err(fail(400, "invalid smart tier nudge"));
                }
                Some(dir)
            }
            _ => return Err(fail(400, "invalid smart tier nudge")),
        };
        match dir {
            Some(dir) => record["smartTierNudge"] = Value::String(dir),
            None => {
                record
                    .as_object_mut()
                    .expect("session")
                    .remove("smartTierNudge");
            }
        }
    }
    Ok(())
}

fn clear_stale_task_error(record: &mut Value) {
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

fn sync_active_cli_state(record: &mut Value) {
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

fn is_materializable_pending(record: &Value, pending: &Value) -> bool {
    if pending.is_null() {
        return false;
    }
    if pending["source"].as_str() == Some("cli_handoff") || pending["fresh"] == true {
        return false;
    }
    if !pending["profile"].is_object() {
        return false;
    }
    let active_cli = record["cli"].as_str().unwrap_or("claude");
    pending["cli"]
        .as_str()
        .is_none_or(|cli| cli.is_empty() || cli == active_cli)
}

fn materialize_pending_profile(record: &mut Value) {
    let pending = record["pendingConfiguration"].clone();
    let Some(profile) = pending["profile"].as_object() else {
        return;
    };
    let prev_provider = record["provider"].clone();
    let prev_selection = record["providerSelection"].clone();
    for key in CONFIG_FIELDS {
        if let Some(setting) = profile.get(key) {
            record[key] = setting.clone();
        }
    }
    if record["provider"] != prev_provider
        || !multicc_core::auto_provider_selection_key::same_policy(
            &record["providerSelection"],
            &prev_selection,
        )
    {
        if let Some(map) = record.as_object_mut() {
            map.remove("autoProviderLastRoute");
        }
    }
    record["pendingConfiguration"] = Value::Null;
}

fn detach_view(
    root: &Path,
    home: &Path,
    draft: &mut Value,
    provider_id: &str,
) -> Result<bool, String> {
    let (patch, fallback) = super::super::providers::sessions::detach_patch(draft, provider_id);
    if patch.as_object().is_none_or(|fields| fields.is_empty()) {
        return Ok(false);
    }
    let mut candidate = draft.clone();
    // The route stays in the catalog until all references are detached.
    let result = apply_profile_with_smart_backfill(root, home, &mut candidate, &patch, false);
    let result = match (result, fallback) {
        (Err(error), Some(manual)) if error.starts_with("HTTP:400:") => {
            candidate = draft.clone();
            apply_profile(root, home, &mut candidate, &manual)
        }
        (result, _) => result,
    };
    let result = match result {
        Err(error) if error.starts_with("HTTP:400:") => {
            let mut reset = Map::new();
            if patch.get("provider").is_some() || patch.get("providerSelection").is_some() {
                reset.insert("providerSelection".into(), Value::Null);
                reset.insert("provider".into(), Value::Null);
                reset.insert("model".into(), Value::Null);
            }
            if patch.get("subagent").is_some() {
                reset.insert("subagent".into(), Value::Null);
            }
            candidate = draft.clone();
            apply_profile(root, home, &mut candidate, &Value::Object(reset))
        }
        other => other,
    };
    result?;
    *draft = candidate;
    Ok(true)
}

async fn patch(app: &App, id: &str, body: &Value, require_idle: bool) -> Result<Value, String> {
    if body.get("cli").is_some() {
        return Err(fail(
            400,
            "cli cannot be changed with PATCH; use POST /api/sessions/:id/switch-cli",
        ));
    }
    let (root, home, request, session_id) = (
        app.data_root.clone(),
        app.home_dir.clone(),
        body.clone(),
        id.to_owned(),
    );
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
                let codex_provider_changed = record["kind"] == "chat"
                    && cli_capability::name_of(text(&draft["cli"])) == "codex"
                    && draft["provider"] != record["provider"];
                if codex_provider_changed {
                    let native_id = record["cliSessionId"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                    if let Some(native_id) = native_id {
                        let prepared = multicc_core::cli_switch_route::prepare(
                            &multicc_core::cli_switch_route::Input {
                                cli: "codex".into(),
                                logical_session_id: session_id.clone(),
                                home_dir: home.clone(),
                                native_session_id: Some(native_id),
                                from_provider_id: record["provider"].as_str().map(str::to_owned),
                                to_provider_id: draft["provider"].as_str().map(str::to_owned),
                                fresh: false,
                            },
                        )
                        .map_err(|error| {
                            if error.starts_with("CODEX_SESSION_ROLLOUT_AMBIGUOUS:")
                                || error.starts_with("CODEX_SESSION_ROUTE_SOURCE_CHANGED:")
                                || error.starts_with("CODEX_SESSION_ROLLOUT_RACE:")
                            {
                                fail(409, &error)
                            } else {
                                error
                            }
                        })?;
                        if prepared.native_session_exists == Some(false) {
                            draft["cliSessionId"] = Value::Null;
                            if let Some(map) = draft.as_object_mut() {
                                map.remove("_streamSessionId");
                            }
                        }
                    }
                }
                *record = draft;
                if config_changed {
                    clear_stale_task_error(record);
                }
                sync_active_cli_state(record);
            }
        } else if cli_accounts_changed && !busy {
            clear_stale_task_error(record);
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

pub(super) async fn detach_provider_session(
    app: &App,
    id: &str,
    kind: &str,
    provider_id: &str,
) -> Result<Value, String> {
    let (root, home, kind, provider_id) = (
        app.data_root.clone(),
        app.home_dir.clone(),
        kind.to_owned(),
        provider_id.to_owned(),
    );
    // Idle task-execution slots detach like any session (force delete must
    // clear their lanes); busy ones — a running turn on this provider — are
    // refused below like any busy session.
    let record = owner::change_internal_slot_record(app, id, move |record, busy| {
        if matches!(record["type"].as_str(), Some("aux" | "gateway")) {
            return Err(fail(400, "system session cannot be renamed"));
        }
        if busy {
            return Err(fail(409, "session configuration is active or pending"));
        }
        let original = record.clone();
        let mut active_changed = false;
        if is_materializable_pending(record, &record["pendingConfiguration"]) {
            materialize_pending_profile(record);
            active_changed = true;
        }
        if super::super::providers::sessions::matches_cli(record, &kind)
            && super::super::providers::sessions::fields(record, &provider_id)
                .iter()
                .any(|(_, matched)| *matched)
            && detach_view(&root, &home, record, &provider_id)?
        {
            active_changed = true;
        }
        if !record["pendingConfiguration"].is_null()
            && record["pendingConfiguration"]["profile"].is_object()
        {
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
            if super::super::providers::sessions::matches_cli(&draft, &kind)
                && super::super::providers::sessions::fields(&draft, &provider_id)
                    .iter()
                    .any(|(_, matched)| *matched)
                && detach_view(&root, &home, &mut draft, &provider_id)?
            {
                let profile = CONFIG_FIELDS
                    .into_iter()
                    .map(|key| (key.to_owned(), draft[key].clone()))
                    .collect::<Map<String, Value>>();
                record["pendingConfiguration"]["profile"] = Value::Object(profile);
                record["pendingConfiguration"]["updatedAt"] = json!(iso_timestamp_now());
            }
        }
        if active_changed && *record != original {
            clear_stale_task_error(record);
            sync_active_cli_state(record);
        }
        Ok(())
    })
    .await?;
    let mut result = record;
    result
        .as_object_mut()
        .ok_or("invalid session record")?
        .remove("creationRequestHash");
    Ok(result)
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
        let has_fork = fork.is_some();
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
        if has_fork {
            multicc_core::chat_history_index_db::note_mutation();
        }
        Ok((record, directory))
    }).await
}

fn git(repo: &Path, args: &[&str]) -> Result<String, String> {
    git_with_index(repo, args, None)
}

fn git_with_index(repo: &Path, args: &[&str], index: Option<&Path>) -> Result<String, String> {
    let mut command = multicc_core::git_binary::command_in(repo);
    command
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null());
    if let Some(index) = index {
        command.env(
            "GIT_INDEX_FILE",
            worktree_sync::strip_windows_verbatim(index).as_os_str(),
        );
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
            let index = Some(index.as_path());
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
        let path = worktree_sync::strip_windows_verbatim(path);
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

fn path_missing(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && matches!(
            std::fs::symlink_metadata(path),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound
        )
}

fn worktree_disposal(
    dir: &Value,
    record: &Value,
    rows: &[V],
    force: bool,
) -> Result<Option<(PathBuf, PathBuf, String)>, String> {
    let owns_checkout = record["worktreePath"]
        .as_str()
        .is_some_and(|p| !p.is_empty())
        && !js::serde::truthy(&record["workspaceOwnerSessionId"]);
    if rows.iter().any(|row| {
        let other = js::to_serde(row);
        other["workspaceOwnerSessionId"] == record["id"]
            || (owns_checkout
                && other["id"] != record["id"]
                && directory_list::same_worktree_path(
                    &other["worktreePath"],
                    &record["worktreePath"],
                ))
    }) || record["retiredWorktrees"]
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
    let id = text(&record["id"]);
    let raw_dir = Path::new(text(&dir["path"]));
    let stored_path = Path::new(text(&record["worktreePath"]));
    if path_missing(raw_dir) && path_missing(stored_path) {
        let expected_branch = format!("multicc/{id}");
        let expected_dir = raw_dir.join(WORKTREE_SUBDIR).join(id);
        // checkout() canonicalizes the repo, so the saved Windows path may
        // have a verbatim prefix. The deleted directory cannot be resolved again.
        let matches_dir = worktree_sync::strip_windows_verbatim(stored_path)
            == worktree_sync::strip_windows_verbatim(&expected_dir);
        if !matches_dir || record["branch"] != expected_branch {
            return Err(fail(409, "workspace_identity_conflict"));
        }
        return Ok(None);
    }
    let (repo, path, branch, base) = checkout(dir, id)?;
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
        if !force && !git(&path, &["status", "--porcelain"])?.is_empty() {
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

async fn check_history_deletion(app: &App, id: &str, force: bool) -> Result<(), String> {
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
        if force || references.is_empty() {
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
    check_history_deletion(app, id, force).await?;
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
    check_history_deletion(app, id, force).await?;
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
        let repo = Path::new(input("repo")?);
        let path = Path::new(input("path")?);
        if path_missing(repo) && path_missing(path) {
            None
        } else {
            directory_list::remove_worktree_report(
                repo,
                path,
                input("branch")?,
                input("baseBranch")?,
                force,
            )
            .await
            .map_err(|error| cleanup_pending(id, &error, None))?
            .get("backup")
            .filter(|backup| !backup.is_null())
            .cloned()
        }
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
    let replayed_messages = history.len();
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
    let (mut record, directory) = create_record(app, dir, input, false, Some(fork)).await?;
    let new_id = text(&record["id"]).to_owned();
    let task = owner::adopt_first_task(app, &new_id, directory).await?;
    let task_id = task["id"].as_str().ok_or("missing task id")?;
    let task_dir = task["dirId"].as_str().ok_or("missing task directory")?;
    change_task_binding(
        app,
        TaskSessionBinding {
            task_id,
            session_id: &new_id,
            dir_id: task_dir,
        },
        true,
    )
    .await?;
    record["taskBoundTaskId"] = task["id"].clone();
    record["taskId"] = task["id"].clone();
    Ok(json!({
        "ok": true,
        "id": record["id"],
        "sessionId": record["id"],
        "taskId": record["taskId"],
        "replayedMessages": replayed_messages,
        "session": record,
        "url": format!("/?id={}", text(&record["id"])),
    }))
}

#[cfg(test)]
mod disposal_tests {
    use super::*;

    #[test]
    fn missing_checkout_still_requires_the_original_repo_and_branch() {
        let root = std::env::temp_dir().canonicalize().unwrap();
        let repo = root.join(random_id::random_uuid_v4().unwrap());
        let dir = json!({"path": worktree_sync::strip_windows_verbatim(&repo)});
        let mut record = json!({
            "id": "chat",
            "branch": "multicc/chat",
            "worktreePath": repo.join(WORKTREE_SUBDIR).join("chat")
        });
        assert!(worktree_disposal(&dir, &record, &[], false)
            .unwrap()
            .is_none());

        let conflict = fail(409, "workspace_identity_conflict");
        record["branch"] = json!("multicc/other");
        assert_eq!(
            worktree_disposal(&dir, &record, &[], true),
            Err(conflict.clone())
        );
        record["branch"] = json!("multicc/chat");
        record["worktreePath"] = json!(repo.join("other").join(WORKTREE_SUBDIR).join("chat"));
        assert_eq!(worktree_disposal(&dir, &record, &[], true), Err(conflict));
    }
}

#[cfg(test)]
mod model_route_tests {
    use super::*;

    #[test]
    fn builtin_sources_are_explicit_and_resolve_to_the_selected_account() {
        use multicc_cli_relay::{aux_transport, builtin_routes};
        use multicc_cli_runner::cli_runner::env::prepare_vendor_provider_for_candidate;
        let home = std::env::temp_dir().join(multicc_core::random_id::random_uuid_v4().unwrap());
        for (path, data) in [
            (
                ".config/opencode/opencode.json",
                json!({"provider":{"opencode":{"options":{"apiKey":"mock-zen-secret"}}}}),
            ),
            (
                ".local/share/opencode/auth.json",
                json!({"opencode-go":{"type":"api","key":"mock-go-secret"}}),
            ),
            (
                ".commandcode/auth.json",
                json!({"apiKey":"mock-command-secret"}),
            ),
            (
                ".multicc/official-accounts/cli-keys/commandcode/0123456789abcdef.json",
                json!({"apiKey":"mock-other-secret","label":"Other"}),
            ),
        ] {
            let file = home.join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, data.to_string()).unwrap();
        }
        let mut rows = vec![];
        builtin_routes::append_catalog(&home, &mut rows);
        assert_eq!(rows.len(), 4);
        assert!(!json!(rows).to_string().contains("-secret"));
        for (id, model, expected, key) in [
            (
                "builtin-opencode-go",
                "gpt-6-luna",
                "https://opencode.ai/inference/go/openai/v1/responses",
                "mock-go-secret",
            ),
            (
                "builtin-opencode",
                "claude-sonnet-5-6",
                "https://opencode.ai/inference/anthropic/v1/messages",
                "mock-zen-secret",
            ),
            (
                "builtin-commandcode",
                "deepseek/deepseek-v4.1-flash",
                "https://api.commandcode.ai/provider/v1/chat/completions",
                "mock-command-secret",
            ),
            (
                "builtin-commandcode-0123456789abcdef",
                "gpt-6-astra",
                "https://api.commandcode.ai/provider/v1/responses",
                "mock-other-secret",
            ),
        ] {
            let row = rows.iter().find(|row| row["id"] == id).unwrap();
            assert_eq!(row["compatibleClis"], json!(["builtin"]));
            assert!(row["modelOptions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|option| option == model));
            assert!(!provider_exists(&home, &home, "claude", id).unwrap());
            let mut record = json!({"cli":"builtin"});
            apply_profile(
                &home,
                &home,
                &mut record,
                &json!({"provider":id,"model":model}),
            )
            .unwrap();
            let plan = prepare_vendor_provider_for_candidate(
                &home,
                &home,
                "builtin",
                &js::from_serde(&record),
                id,
                None,
            )
            .unwrap()
            .unwrap();
            assert!(plan.env.iter().all(|(_, value)| !value.contains("-secret")));
            assert!(plan
                .env
                .iter()
                .any(|(name, value)| name == "MULTICC_AUX_PROVIDER_ID" && value == id));
            let mut target = aux_transport::resolve_target_for_provider(
                &home,
                &home,
                &plan.id,
                None,
                plan.model.as_deref(),
            )
            .unwrap();
            builtin_routes::set_session(&mut target, id, "session-1");
            assert_eq!(target.url, expected);
            assert_eq!(target.model, model);
            assert!(target.headers.values().any(|value| value == "session-1"));
            assert_eq!(aux_transport::collect_target_secrets(&target), [key]);
        }
        let mut record = json!({"cli":"builtin","model":"stale-model"});
        apply_profile(
            &home,
            &home,
            &mut record,
            &json!({"provider":"builtin-opencode-go"}),
        )
        .unwrap();
        assert!(record["model"].is_null());
        assert!(
            apply_profile(&home, &home, &mut record, &json!({"model":"unknown-model"})).is_err()
        );
        assert!(builtin_routes::resolve(
            &home,
            &home,
            "builtin-opencode-go",
            Some("unknown-model")
        )
        .is_err());
        std::fs::remove_file(home.join(".commandcode/auth.json")).unwrap();
        assert!(builtin_routes::resolve(&home, &home, "builtin-commandcode", None).is_err());
        std::fs::write(home.join("providers.json"), json!({"providers":[{"id":"builtin-oc-local","name":"saved","appType":"codex","protocol":"openai_responses"}]}).to_string()).unwrap();
        assert!(!builtin_routes::use_local(&home, &home, "builtin-oc-local").unwrap());
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn codex_profile_model_is_rebound_to_the_selected_provider() {
        let dir =
            std::env::temp_dir().join(format!("multicc-profile-model-{}", std::process::id()));
        let root = dir.join("root");
        let home = dir.join("home");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            root.join("providers.json"),
            serde_json::to_vec(&json!([{
                "id": "kimi",
                "appType": "codex",
                "name": "Kimi For Coding",
                "settingsConfig": {
                    "config": "model = \"kimi-for-coding\"\n",
                    "modelCatalog": {"models": ["kimi-for-coding"]}
                }
            }]))
            .unwrap(),
        )
        .unwrap();
        let mut record = json!({
            "cli": "codex",
            "provider": "old-provider",
            "model": "gemini-4-carbon",
            "providerSelection": null
        });
        apply_profile(
            &root,
            &home,
            &mut record,
            &json!({"provider": "kimi", "model": "gemini-4-carbon"}),
        )
        .unwrap();
        assert_eq!(record["provider"], "kimi");
        assert_eq!(record["model"], "kimi-for-coding");
        let _ = std::fs::remove_dir_all(dir);
    }
}

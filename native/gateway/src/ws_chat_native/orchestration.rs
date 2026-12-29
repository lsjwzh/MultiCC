//! Bind scheduler delivery to the same task, execution and live turn as chat.
use std::sync::Arc;

use multicc_core::{
    js,
    task_domain::{normalize, repository},
};
use serde_json::{json, Value};

use super::{shell, shell_http, store};
use crate::app::App;

pub(crate) async fn dispatch_target(
    app: &Arc<App>,
    target: &str,
    allow_terminal: bool,
) -> Result<Value, String> {
    let root = app.data_root.clone();
    let owner = app.session_records()?;
    let id = target.to_owned();
    let bound = shell::blocking(move || {
        let records = store::records(&owner)?;
        let record = store::lookup(&records, &id).ok_or("target_not_found")?;
        let task = shell::task_store(&root)?.chat_task_for_session(&id)?;
        let task_id = task["id"].as_str().ok_or("target_task_not_found")?;
        let board = repository::read_board_snapshot(&root.join("task_board.json"))?;
        let row = &board["tasks"][task_id];
        if row["deleting"] == true
            || board["deletedTaskIds"]
                .as_array()
                .is_some_and(|ids| ids.iter().any(|v| v == task_id))
        {
            return Err("target_task_not_found".into());
        }
        if !allow_terminal
            && [
                "archived",
                "completed",
                "cancelled",
                "failed",
                "interrupted",
            ]
            .iter()
            .any(|status| row["status"] == *status || task["status"] == *status)
        {
            return Err("target_task_terminal".into());
        }
        Ok(json!({"chatId":id,"taskId":task_id,"label":store::text(record,"label")}))
    })
    .await?;
    super::air_workspace::restore(app, target)
        .await
        .map_err(|error| error.message)?;
    let session = app.native_chat.session(app, target).await?;
    if !shell::supported(&*session.lock().await) {
        return Err("target_execution_unavailable".into());
    }
    Ok(bound)
}

pub(crate) async fn create_dispatch_target(
    app: &Arc<App>,
    owner: &str,
    client: &str,
    spec: Value,
) -> Result<Value, String> {
    let _task = app.task_shell_write.lock().await;
    let _records = app.native_chat.records.lock().await;
    let records = app.session_records()?;
    let (root, owner, client) = (app.data_root.clone(), owner.to_owned(), client.to_owned());
    let home = app.home_dir.clone();
    shell::blocking(move || {
        let snapshot = store::records(&records)?;
        let source = store::lookup(&snapshot, &owner).ok_or("source_session_missing")?;
        let directory = shell::read_directory(&records, source)?;
        if directory.is_null()
            || spec["dirId"]
                .as_str()
                .is_some_and(|dir| directory["id"] != dir)
        {
            return Err("target_directory_not_found".into());
        }
        let mut spec = spec;
        let employee_id = match spec.get("assigneeEmployeeId") {
            None | Some(Value::Null) => None,
            Some(Value::String(id)) if multicc_core::employee_store::is_valid_employee_id(id) => Some(id.as_str()),
            Some(_) => return Err("invalid_employee_id".into()),
        };
        let employee = if let Some(id) = employee_id {
            let employees = multicc_core::employee_store::EmployeeStore::open(
                &multicc_core::employee_store::db_path_for(&root),
            ).map_err(|e| e.message())?;
            let row = employees.get(id).map_err(|e| e.message())?
                .ok_or("employee_not_found")?;
            let bundle = multicc_core::employee_store::task_policy::task_defaults(&row, &spec)
                .map_err(|e| if row.archived_at.is_some() { "employee_archived".to_owned() } else { e.message() })?;
            if let Some(defaults) = bundle["runtime"].as_object() {
                let target = spec.as_object_mut().ok_or("invalid task spec")?;
                for (key, value) in defaults {
                    target.entry(key.clone()).or_insert_with(|| value.clone());
                }
            }
            Some(json!({"id":row.id,"snapshot":bundle["snapshot"],"employeeRoleBinding":bundle["employeeRoleBinding"]}))
        } else {
            None
        };
        let title = spec["title"].as_str().ok_or("title required")?;
        let selected_cli = spec
            .get("cli")
            .cloned()
            .or_else(|| source.get("cli").map(js::to_serde));
        let cli_name = selected_cli
            .as_ref()
            .and_then(Value::as_str)
            .unwrap_or("claude")
            .to_owned();
        // Effort/agent shape how the worker works, so they may follow the
        // source session only within the same CLI family (lane variants such
        // as claude/claude-exp share a family). Across families the source's
        // values are exactly the cross-CLI leakage task_defaults drops for
        // employee defaults; do not reintroduce them from the dispatcher.
        let source_cli = source
            .get("cli")
            .map(js::to_serde)
            .and_then(|value| value.as_str().map(str::to_owned))
            .unwrap_or_default();
        let same_cli_family =
            cli_name.trim_end_matches("-exp") == source_cli.trim_end_matches("-exp");
        let mut runtime = serde_json::Map::new();
        if let Some(value) = selected_cli {
            runtime.insert("cli".into(), value);
        }
        // Routing is deliberately NOT inherited from the dispatching session.
        // Copying the Master's pinned `provider`/`model` pins the new task to a
        // single line, and a pinned line has no failover pool: one upstream 429
        // then kills the whole task. Callers request `"smart"` or a preset via
        // `providerSelection`, or leave both unset to fall back to the lane's
        // static default.
        for key in ["model", "provider", "providerSelection"] {
            if let Some(value) = spec.get(key).cloned() {
                runtime.insert(key.into(), value);
            }
        }
        // Effort and agent shape *how* the worker works rather than which line
        // it dials, so they still follow the source within the same CLI family.
        for key in ["effort", "agent"] {
            let inherited = if same_cli_family { source.get(key) } else { None };
            if let Some(value) = spec
                .get(key)
                .cloned()
                .or_else(|| inherited.map(js::to_serde))
            {
                runtime.insert(key.into(), value);
            }
        }
        if let Some(raw) = runtime.get("providerSelection").cloned() {
            let resolved = match &raw {
                // What the dispatch tools emit: a policy name to materialize.
                Value::String(request) => {
                    resolve_provider_selection(&root, &home, &cli_name, request)?
                }
                // A literal selection is only reachable over the paired-machine
                // HTTP body, so it goes through the same normalizer as the
                // session configuration route instead of being stored verbatim.
                Value::Object(_) => {
                    let enriched =
                        crate::app::run_config_presets::enrich_official_global_smart_selection(
                            &root, &home, &raw,
                        );
                    normalize_selection(&enriched)
                }
                _ => None,
            };
            match resolved {
                Some(selection) => runtime.insert("providerSelection".into(), selection),
                // Too few usable lines for a pool, or a rejected shape: drop
                // the request rather than fail the dispatch, which lands back
                // on this machine's default policy below.
                None => runtime.remove("providerSelection"),
            };
        }
        // Nothing pinned and no pool for the turn to fail over inside: fall
        // back to this machine's default line for the lane, exactly as the
        // task-creation route does, instead of silently reusing the
        // dispatcher's own line.
        let pinned = ["provider", "providerSelection"]
            .iter()
            .any(|key| runtime.get(*key).is_some_and(|value| !value.is_null()));
        if !pinned {
            let smart_selection = matches!(
                cli_name.as_str(),
                "claude" | "claude-exp" | "codex" | "codex-exp"
            )
            .then(|| {
                crate::app::run_config_presets::build_default_smart_selection(
                    &root, &home, &cli_name,
                )
            })
            .flatten();
            if let Some(selection) = smart_selection {
                let target_cli = multicc_core::cli_capability::name_of(&cli_name);
                let primary = selection["candidates"].as_array().and_then(|rows| {
                    rows.iter()
                        .find(|candidate| {
                            candidate["cli"]
                                .as_str()
                                .map(multicc_core::cli_capability::name_of)
                                .as_deref()
                                == Some(target_cli.as_str())
                        })
                        .or_else(|| rows.first())
                });
                if let Some(primary) = primary {
                    if let Some(pid) = primary["providerId"].as_str().filter(|s| !s.is_empty()) {
                        runtime.insert("provider".into(), json!(pid));
                    }
                    if let Some(primary_cli) = primary["cli"].as_str().filter(|s| !s.is_empty()) {
                        let canonical = multicc_core::cli_capability::name_of(primary_cli);
                        if canonical != target_cli {
                            runtime.insert("cli".into(), json!(canonical));
                        }
                    }
                }
                runtime.insert("providerSelection".into(), selection);
            } else if let Some(default) = lane_default_provider(&root, &home, &cli_name)? {
                runtime.insert("provider".into(), default);
            }
        }
        if employee.is_some() {
            for key in ["claudeWorkflow", "preferSubtasks", "subagent", "rolePrompt", "rolePresetId"] {
                if let Some(value) = spec.get(key) {
                    runtime.insert(key.into(), value.clone());
                }
            }
        }
        let runtime = Value::Object(runtime);
        if !shell::supported_cli(&js::from_serde(&runtime)) {
            return Err("target_execution_unavailable".into());
        }
        let mut tasks = shell::task_store(&root)?;
        let (key, task) = tasks.reserve_standalone_employee_task(
            &directory["id"], &client, title, runtime, employee,
        )?;
        shell_http::execution(&root, &records, &task)?;
        let execution = task["sessionId"].as_str().ok_or("target_not_found")?;
        let readback = store::records(&records)?;
        let record = store::lookup(&readback, execution).ok_or("target_not_found")?;
        let path = root.join("task_board.json");
        let mut board = repository::read_board_snapshot(&path)?;
        if board.is_null() {
            board = normalize::empty();
        }
        super::first_tasks::index(&path, &mut board, &task)?;
        if task["assigneeEmployeeId"].is_string() {
            let id = task["id"].as_str().ok_or("target_task_not_found")?;
            let card = &mut board["tasks"][id];
            let mut changed = false;
            for field in ["assigneeEmployeeId", "assigneeSnapshot", "employeeRoleBinding"] {
                if card[field] != task[field] {
                    card[field] = task[field].clone();
                    changed = true;
                }
            }
            if changed {
                let revision = board["revision"].as_u64().ok_or("invalid task board revision")?;
                board["revision"] = json!(revision.checked_add(1).ok_or("invalid task board revision")?);
                repository::save_board(&path, &mut board, Some(&json!(revision)), false)?;
            }
        }
        tasks.complete_schedule_task(&key, &js::to_serde(record), &directory)?;
        Ok(json!({"chatId":execution,"taskId":task["id"],"label":title}))
    })
    .await
}

/// Materializes a `new_task.provider_selection` request into a concrete
/// `providerSelection`: `"smart"` builds the global smart pool over every
/// usable line, any other value names a saved run-config preset. Returns
/// `Ok(None)` when the resulting pool is smaller than the two candidates auto
/// routing needs, so the caller can fall back to the machine default.
fn resolve_provider_selection(
    root: &std::path::Path,
    home: &std::path::Path,
    cli: &str,
    request: &str,
) -> Result<Option<Value>, String> {
    use multicc_core::run_config_presets;
    let document: Value = std::fs::read(root.join("run-config-presets.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .unwrap_or(Value::Null);
    let presets: Vec<Value> = document["presets"].as_array().cloned().unwrap_or_default();
    let official_override = document
        .get(crate::app::run_config_presets::OFFICIAL_OVERRIDE_KEY)
        .filter(|value| value.is_object())
        .cloned();
    let is_official = request.eq_ignore_ascii_case("smart")
        || request == run_config_presets::OFFICIAL_GLOBAL_SMART_ID;
    let mut preset = if is_official {
        run_config_presets::official_preset_with_override(official_override.as_ref())
    } else {
        presets
            .into_iter()
            .find(|preset| preset["id"].as_str() == Some(request))
            .ok_or_else(|| "provider_selection_not_found".to_string())?
    };
    // Explicit native rows bypass the managed provider inventory.
    if let Some(rows) = preset["candidates"].as_array_mut() {
        let logins = multicc_core::provider_catalog::LocalLogins::read(root)?;
        if logins.agy_unavailable(home, None) {
            rows.retain(|row| {
                !row["providerId"]
                    .as_str()
                    .is_some_and(|id| id.starts_with("agy-native:"))
            });
        }
    }
    let providers = if is_official {
        multicc_core::provider_catalog::list(root, home, "").unwrap_or_default()
    } else {
        provider_catalog_for(root, home, cli)
    };
    Ok(run_config_presets::build_selection_from_preset(
        &preset, &providers, cli,
    ))
}

/// Runs a caller-supplied literal selection through the same normalizer the
/// session configuration route uses, so a dispatched task never persists a
/// shape the turn-time resolver would reject. `None` means "use the default
/// policy". Server-built selections skip this: `build_selection_from_preset`
/// already emits the canonical shape the turn-time resolver expects.
fn normalize_selection(selection: &Value) -> Option<Value> {
    let request = json!({
        "input": selection,
        "facts": multicc_core::provider_misc::routing_facts(),
    });
    let detail = multicc_core::auto_provider_config::normalize_stored_provider_selection_detail(
        &request.to_string(),
    )
    .ok()?;
    serde_json::from_str::<Value>(&detail)
        .ok()?
        .get("selection")
        .cloned()
        .filter(|value| !value.is_null())
}

/// This machine's configured default line for the lane, mirroring the task
/// creation route so a dispatched task starts where a hand-made one would.
fn lane_default_provider(
    root: &std::path::Path,
    home: &std::path::Path,
    cli: &str,
) -> Result<Option<Value>, String> {
    if !matches!(cli, "claude" | "claude-exp" | "codex" | "codex-exp") {
        return Ok(None);
    }
    let Some(family) = multicc_core::provider_registry::app_type_for_cli(cli) else {
        return Ok(None);
    };
    let defaults = multicc_core::provider_defaults_store::ProviderDefaultsStore::open(
        root.join("provider-defaults.json"),
    );
    defaults.assert_readable().map_err(str::to_owned)?;
    multicc_core::provider_catalog::normalize_default(
        root,
        home,
        family,
        &js::to_serde(&defaults.get(family)),
    )
    .map(Some)
    .map_err(str::to_owned)
}

fn provider_catalog_for(root: &std::path::Path, home: &std::path::Path, cli: &str) -> Vec<Value> {
    let kind = if matches!(cli, "codex" | "codex-exp") {
        "codex"
    } else {
        "claude"
    };
    multicc_core::provider_catalog::list(root, home, kind).unwrap_or_default()
}

pub(crate) async fn wake_session(app: &Arc<App>, id: &str) -> Result<(), String> {
    let (root, execution) = (app.data_root.clone(), id.to_owned());
    let owner = app.session_records()?;
    let task = shell::blocking(move || {
        let all = store::records(&owner)?;
        if store::lookup(&all, &execution).is_none() {
            return Ok(None);
        }
        let task = shell::task_store(&root)?.chat_task_for_session(&execution)?;
        Ok(task["id"].as_str().map(ToOwned::to_owned))
    })
    .await?;
    if let Some(task) = task {
        super::air_workspace::restore(app, id)
            .await
            .map_err(|error| error.message)?;
        let session = app.native_chat.session(app, id).await?;
        let busy = {
            let state = session.lock().await;
            state.active.is_some() || state.shell_worker
        };
        if busy {
            super::question_delivery::queue_changed_if_modified(app, id, &session).await;
        }
        shell::wake(app, id, &session, task).await;
    }
    Ok(())
}

pub(crate) async fn active_entry(
    app: &App,
    id: &str,
    turn: &str,
) -> Result<Option<String>, String> {
    let session = app.native_chat.session(app, id).await?;
    let state = session.lock().await;
    Ok(state
        .active
        .as_ref()
        .filter(|active| active.id == turn)
        .and_then(|active| active.delivery.clone()))
}

pub(crate) async fn cancel_dispatch(
    app: &App,
    target: &str,
    mut input: Value,
) -> Result<Value, String> {
    let session = if input["cancelRunning"] == true {
        app.native_chat.session(app, target).await.ok()
    } else {
        None
    };
    let mut state = match &session {
        Some(session) => Some(session.lock().await),
        None => None,
    };
    let active = state.as_deref_mut().and_then(|state| state.active.as_mut());
    if let Some(delivery) = active
        .as_ref()
        .filter(|turn| {
            turn.cancel
                .as_ref()
                .is_some_and(|cancel| !cancel.is_closed())
        })
        .and_then(|turn| turn.delivery.as_deref())
    {
        input["activeEntryId"] = json!(delivery);
    }
    let response = app.orchestration.request("dispatchSettle", input).await?;
    if response["interrupt"] == true {
        if let Some(cancel) = active.and_then(super::Active::take_cancel) {
            let _ = cancel.send(());
        }
    }
    Ok(response)
}

pub(crate) async fn cancel_turn(app: &App, id: &str) -> Result<Value, String> {
    let session = app.native_chat.session(app, id).await?;
    let mut state = session.lock().await;
    let Some(active) = state.active.as_mut() else {
        return Ok(json!({"ok":false,"code":"no_active_task"}));
    };
    if !active
        .take_cancel()
        .is_some_and(|cancel| cancel.send(()).is_ok())
    {
        return Ok(json!({"ok":false,"code":"no_active_task"}));
    }
    Ok(json!({"ok":true,"turnId":active.id}))
}

pub(super) fn recover_result(root: &std::path::Path, candidate: &Value) -> Result<Value, String> {
    let session = candidate["sessionId"]
        .as_str()
        .ok_or("missing recovery session")?;
    let entry = candidate["entryId"]
        .as_str()
        .ok_or("missing recovery entry")?;
    if multicc_core::chat_history_file::safe_stem(session.encode_utf16()) != session {
        return Err("invalid recovery session ID".into());
    }
    let path =
        multicc_core::chat_history_file::transcript_path(&root.join("chat_history"), session);
    let mut result = Value::Null;
    multicc_core::chat_history_file::visit_transcript(&path, |message| {
        if store::text(&message, "deliveryId") == entry
            && store::text(&message, "role") == "assistant"
            && !js::truthy_opt(message.get("partial"))
            && js::truthy_opt(message.get("usage"))
        {
            result = json!({"status":"completed","source":"turn_end",
                "text":store::text(&message,"content"),"turnId":store::text(&message,"turnId")});
        }
    })
    .map_err(|error| error.to_string())?;
    Ok(result)
}

pub(crate) async fn reorder(app: &App, session: &str, mut input: Value) -> Result<Value, String> {
    if input["entryId"].as_str().is_none_or(str::is_empty) {
        return Ok(json!({"ok":false,"code":"queued_entry_not_found"}));
    }
    let root = app.data_root.clone();
    let owner = app.session_records()?;
    let session = session.to_owned();
    let scheduler = app.orchestration.clone();
    shell::blocking(move || {
        let all = store::records(&owner)?;
        let record = store::lookup(&all, &session).ok_or("target_not_found")?;
        let state = super::question::read(&root, &session, record)?;
        input["sessionId"] = json!(session);
        input["actorJson"] = json!("user").to_string().into();
        input["initialStateJson"] = json!({
            "pendingQuestion":js::to_serde(&state.pending),"activeTurn":js::to_serde(&state.active),
            "category":js::to_serde(&state.category),
        })
        .to_string()
        .into();
        scheduler.with(|db| {
            let at = shell::now();
            input["at"] = json!(at);
            input["ensuredAt"] = json!(at);
            input["expectedRevision"] =
                db.request("info", &Value::Null)?["state"]["revision"].clone();
            let raw = db.request("scheduleReorder", &input)?;
            let encoded = raw["resultJson"].as_str().ok_or("missing queue result")?;
            multicc_core::json_lenient::from_str(encoded).map_err(|error| error.to_string())
        })
    })
    .await
}

pub(crate) async fn queue_control(
    app: &App,
    id: &str,
    operation: &'static str,
    mut input: Value,
) -> Result<Value, String> {
    let session = app.native_chat.session(app, id).await?;
    let mut current = session.lock().await;
    let insert = input["action"] == "insert_queued";
    if !insert && current.active.is_some() {
        return Ok(json!({"ok":false,"code":"active_task_not_frozen"}));
    }
    input["sessionId"] = json!(id);
    input["at"] = json!(shell::now());
    let result = app.orchestration.request(operation, input).await?;
    if insert && result["ok"] == true {
        if let Some(cancel) = current
            .active
            .as_mut()
            .and_then(|active| active.take_cancel_for("insert_queued"))
        {
            let _ = cancel.send(());
        }
        drop(current);
        crate::app::unattended_runtime::pause_on_user_takeover(app, id, "input").await;
    }
    Ok(result)
}

pub(crate) async fn retry_queue(
    app: &App,
    session: &str,
    input: &Value,
    key: Option<&str>,
) -> Result<Value, String> {
    let state = app.native_chat.session(app, session).await?;
    let current = state.lock().await;
    if current.active.is_some() {
        return Ok(json!({"ok":false,"code":"active_task_not_retryable"}));
    }
    let (root, id, record) = (
        app.data_root.clone(),
        session.to_owned(),
        current.stored.record.clone(),
    );
    let task = shell::blocking(move || {
        Ok(shell::task_store(&root)?.chat_task_for_session(&id)?["id"].clone())
    })
    .await?;
    if !task.is_string() {
        return Ok(json!({"ok":false,"code":"active_task_not_retryable"}));
    }
    let (root, id) = (app.data_root.clone(), session.to_owned());
    let message = input["text"]
        .as_str()
        .map(multicc_core::js::js_trim)
        .filter(|msg| !msg.is_empty())
        .unwrap_or("请继续刚才未完成的任务。")
        .to_owned();
    let action = input["action"].clone();
    let key = key.map(ToOwned::to_owned);
    let scheduler = app.orchestration.clone();
    shell::blocking(move || {
        let saved = super::question::read(&root, &id, &record)?;
        scheduler.with(|db| {
            let queue = db.request("schedulerQueue", &json!({"sessionId":id,"at":shell::now()}))?;
            if queue["classifyState"] != "E" {
                return Ok(json!({"ok":false,"code":"active_task_not_retryable"}));
            }
            let lineage = queue.get("active").filter(|active| !active.is_null())
                .unwrap_or(&queue["lastDecision"]);
            let input = json!({"sessionId":id,"text":message,"source":"manual-resolution","workKind":action,
                "idempotencyKey":key.as_deref().map(str::to_owned).unwrap_or_else(|| format!("{}:{}", action.as_str().unwrap_or("retry"),shell::now())),
                "activeEntryId":queue["active"]["entryId"],
                "initialState":{"pendingQuestion":js::to_serde(&saved.pending),"activeTurn":js::to_serde(&saved.active),"category":js::to_serde(&saved.category)},
                "options":{"nativeStandalone":true,"originContinue":true,"taskId":task,"originDispatchId":lineage["originDispatchId"],"clientMsgId":key}});
            shell::admit_queue(db, input.to_string())
        })
    }).await
}

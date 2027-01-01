//! Native delivery through the durable scheduler and workspace writer fence.
use super::{
    error_frame, lifecycle, prepare_turn, provider::Provider, run_turn, store, Session, ShellRoute,
    TurnEnd, TurnInput,
};
use crate::app::{orchestration_routes::Scheduler, App};
use multicc_core::{
    auth_runtime, code_revision,
    js::{self, JsValue as V},
    orchestration_owner::OwnerClient,
    orchestration_store, quota_guard, random_id,
    session_records::SessionRecords,
    task_shell::chat::{self, Intent},
    task_store::TaskStore,
};
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::Mutex;

pub(super) fn now() -> i64 {
    auth_runtime::now_ms() as i64
}

pub(super) fn task_store(root: &Path) -> Result<TaskStore, String> {
    let path = root.join("task-shells.sqlite");
    TaskStore::open(path.to_str().ok_or("invalid task store path")?)
}

pub(super) fn adoption_facts(
    root: &Path,
    id: &str,
    record: &V,
    board: &Value,
) -> Result<Value, String> {
    let pending = super::question::read(root, id, record)?.pending;
    let last = store::last_task_message(root, id, board)?;
    Ok(
        json!({"sessionId":id,"record":js::to_serde(record),"taskFirst":true,
        "indexed":board["tasks"],"deleted":board["deletedTaskIds"],"pending":js::to_serde(&pending),"last":last}),
    )
}

pub(super) fn registry(
    root: &Path,
    owner: &SessionRecords,
    request: &Value,
) -> Result<Value, String> {
    let all = store::records(owner)?;
    let mut tasks = task_store(root)?;
    let shell_id = request["shellId"].as_str().unwrap_or_default();
    match request["op"].as_str() {
        Some("open") => {
            let id = request["sessionId"].as_str().unwrap_or_default();
            let record = store::lookup(&all, id).cloned().unwrap_or(V::Null);
            if record == V::Null
                || store::text(&record, "kind") != "chat"
                || ["aux", "gateway"].contains(&store::text(&record, "type").as_str())
                || js::truthy_opt(record.get("taskExecutionSlot"))
                || js::truthy_opt(record.get("experimentalMode"))
            {
                // Let the shared owner preserve the validation error order.
                return tasks.open_chat_shell(
                    &json!({"sessionId":id,"record":js::to_serde(&record),"taskFirst":true}),
                );
            }
            let board = multicc_core::task_domain::repository::read_board_snapshot(
                &root.join("task_board.json"),
            )?;
            tasks.open_chat_shell(&adoption_facts(root, id, &record, &board)?)
        }
        Some("view") => {
            let shell = tasks.shell_record(shell_id)?;
            let source = shell["sourceSessionId"]
                .as_str()
                .and_then(|id| store::lookup(&all, id))
                .map_or(Value::Null, js::to_serde);
            tasks.shell_view(shell_id, &source)
        }
        Some("select-target") => {
            let board = multicc_core::task_domain::repository::read_board_snapshot(
                &root.join("task_board.json"),
            )?;
            let shell = tasks.shell_record(shell_id)?;
            let source = shell["sourceSessionId"]
                .as_str()
                .and_then(|id| store::lookup(&all, id))
                .map_or(Value::Null, js::to_serde);
            let task = request["taskId"].as_str().unwrap_or_default();
            tasks.select_chat_shell_target(&json!({"shellId":shell_id,"taskId":request["taskId"],
                "expectedCursorVersion":request["expectedCursorVersion"],"record":source,
                "indexed":board["tasks"][task],"deleted":board["deletedTaskIds"].as_array().is_some_and(|ids| ids.iter().any(|id| id == task))
            }))
        }
        Some("tasks-resolve") => {
            let board = multicc_core::task_domain::repository::read_board_snapshot(
                &root.join("task_board.json"),
            )?;
            let shell = tasks.shell_record(shell_id)?;
            let source = shell["sourceSessionId"]
                .as_str()
                .and_then(|id| store::lookup(&all, id))
                .map_or(Value::Null, js::to_serde);
            let task_id = request["taskId"].as_str().unwrap_or_default();
            let indexed = board["tasks"].get(task_id).cloned().unwrap_or(Value::Null);
            let indexed_session = indexed["chatSessionId"]
                .as_str()
                .and_then(|id| store::lookup(&all, id))
                .map_or(Value::Null, js::to_serde);
            let deleted = board["deletedTaskIds"]
                .as_array()
                .is_some_and(|ids| ids.iter().any(|id| id == task_id));
            tasks.resolve_chat_shell_task(&json!({
                "shellId": shell_id,
                "taskId": request["taskId"],
                "taskText": request["taskText"],
                "title": request["title"],
                "taskFirst": true,
                "source": source,
                "indexed": indexed,
                "indexedSession": indexed_session,
                "deleted": deleted,
            }))
        }
        Some("context") => {
            let mut trace = tasks.shell_context_trace(&json!({
                "sessionId":request["sessionId"], "receiptId":request["traceId"], "includeMessages":request["includeMessages"]
            }))?;
            // Resolve availability at inspection time without rewriting stored excerpts.
            let board = multicc_core::task_domain::repository::read_board_snapshot(
                &root.join("task_board.json"),
            )?;
            for source in trace["sources"].as_array_mut().into_iter().flatten() {
                let Some(id) = source["taskId"].as_str() else {
                    continue;
                };
                let indexed = &board["tasks"][id];
                let stored = tasks.delivery_record("task", id)?;
                let session = indexed["chatSessionId"]
                    .as_str()
                    .or_else(|| stored["sessionId"].as_str());
                if (indexed.is_null() && stored.is_null())
                    || session
                        .is_some_and(|sid| !sid.is_empty() && store::lookup(&all, sid).is_none())
                {
                    source["missing"] = json!(true);
                }
            }
            Ok(trace)
        }
        Some("links") => {
            let shell = tasks.shell_record(shell_id)?;
            let task_id = request["taskId"]
                .as_str()
                .filter(|id| !id.is_empty())
                .ok_or("task_not_found")?;
            let task = tasks.delivery_record("task", task_id)?;
            if task.is_null() {
                return Err("task_not_found".into());
            }
            let link_id = format!("{shell_id}:{task_id}");
            let body = json!({"shellId": shell_id, "taskId": task_id}).to_string();
            tasks.run(&json!({"op":"set","kind":"link","id":link_id,"body":body}).to_string())?;
            let source = shell["sourceSessionId"]
                .as_str()
                .and_then(|id| store::lookup(&all, id))
                .map_or(Value::Null, js::to_serde);
            tasks.shell_view(shell_id, &source)
        }
        Some("remove-shell") => {
            tasks.shell_record(shell_id)?;
            if let Ok(raw_links) = tasks.run(&json!({"op":"list","kind":"link"}).to_string()) {
                if let Ok(links) = serde_json::from_str::<Value>(&raw_links) {
                    for row in links.as_array().into_iter().flatten() {
                        if row["shellId"].as_str() == Some(shell_id) {
                            if let Some(link_id) = row["id"].as_str() {
                                let _ = tasks.run(
                                    &json!({"op":"remove","kind":"link","id":link_id}).to_string(),
                                );
                            }
                        }
                    }
                }
            }
            tasks.run(&json!({"op":"remove","kind":"shell","id":shell_id}).to_string())?;
            Ok(json!({ "ok": true, "removed": true, "shellId": shell_id }))
        }
        Some("fork") => {
            let task_id = request["taskId"]
                .as_str()
                .filter(|id| !id.is_empty())
                .ok_or("task_not_found")?;
            let source_task = tasks.delivery_record("task", task_id)?;
            if source_task.is_null() {
                return Err("task_not_found".into());
            }
            let body = request.get("body").cloned().unwrap_or_else(|| json!({}));
            let dir_id = source_task["dirId"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or("source_directory_missing")?
                .to_owned();
            let source_session_id = source_task["sessionId"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let source_record = source_session_id
                .as_deref()
                .and_then(|id| store::lookup(&all, id))
                .map(js::to_serde)
                .unwrap_or_else(|| json!({}));
            let uuid = random_id::random_uuid_v4().map_err(|e| e.to_string())?;
            let suffix: String = uuid.chars().filter(|c| *c != '-').take(12).collect();
            let new_task_id = format!("tsk_{suffix}");
            let new_session_id = format!("task-{suffix}");
            let new_shell_id = format!("shl_{suffix}");
            let title = body["title"]
                .as_str()
                .or_else(|| body["label"].as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    let base = source_task["title"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .unwrap_or("新任务");
                    format!("{base} · 分支")
                });
            let directory = owner
                .directory(&js::JsString::from(dir_id.as_str()))?
                .map(|d| js::to_serde(&d))
                .ok_or("directory_not_found")?;
            let dir_path = directory["path"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or("directory_path_missing")?;
            let worktree_path = Path::new(dir_path)
                .join(multicc_core::docs_memory_routes::WORKTREE_SUBDIR)
                .join(&new_session_id);
            let branch = format!("multicc/{new_session_id}");
            let created_iso = multicc_core::session_records::iso_timestamp_now();
            let cli = body["cli"]
                .as_str()
                .filter(|s| !s.is_empty())
                .or_else(|| source_record["cli"].as_str())
                .unwrap_or("claude");
            let mut new_record = json!({
                "id": new_session_id,
                "dirId": dir_id,
                "kind": "chat",
                "cli": cli,
                "label": title,
                "model": body.get("model").filter(|v| !v.is_null()).unwrap_or(&source_record["model"]),
                "effort": body.get("effort").filter(|v| !v.is_null()).unwrap_or(&source_record["effort"]),
                "provider": body.get("provider").filter(|v| !v.is_null()).unwrap_or(&source_record["provider"]),
                "providerSelection": source_record["providerSelection"],
                "agent": source_record["agent"],
                "rolePrompt": source_record["rolePrompt"],
                "claudeWorkflow": source_record["claudeWorkflow"],
                "preferSubtasks": source_record["preferSubtasks"],
                "autoContinue": true,
                "autoCommit": true,
                "autoSync": true,
                "taskBoundTaskId": new_task_id,
                "forkedFromSessionId": source_session_id,
                "forkedFromTaskId": task_id,
                "workspaceState": "planned",
                "worktreePath": worktree_path.to_string_lossy(),
                "branch": branch,
                "createdAt": created_iso,
                "lastWorkAt": created_iso,
            });
            if let Some(obj) = new_record.as_object_mut() {
                obj.retain(|_, v| !v.is_null());
            }
            let session_for_store = new_record.clone();
            let sid_key = new_session_id.clone();
            lifecycle::transact_session(owner, "task-shell.fork", &sid_key, |tables| {
                tables.sessions.insert(js::from_serde(&session_for_store))?;
                Ok(())
            })?;
            if let Some(src_sid) = source_session_id.as_deref() {
                let history_root = root.join("chat_history");
                let src_path =
                    multicc_core::chat_history_file::transcript_path(&history_root, src_sid);
                if let Ok(rows) = store::read_messages(&src_path, src_sid) {
                    if !rows.is_empty() {
                        let (encoded, _) = multicc_core::chat_history_file::encode_rows(&rows);
                        let dst_path = multicc_core::chat_history_file::transcript_path(
                            &history_root,
                            &new_session_id,
                        );
                        if multicc_core::state_file::write_bytes_atomic(
                            &dst_path, &encoded, 0o600, 0o700,
                        )
                        .is_ok()
                        {
                            multicc_core::chat_history_index_db::note_mutation();
                        }
                    }
                }
            }
            let now_ts = now();
            let new_task = json!({
                "id": new_task_id,
                "dirId": dir_id,
                "title": title,
                "status": "open",
                "sessionId": new_session_id,
                "ownerShellId": new_shell_id,
                "taskFirst": true,
                "ready": true,
                "forkedFromTaskId": task_id,
                "createdAt": now_ts,
                "updatedAt": now_ts,
            });
            let new_shell = json!({
                "id": new_shell_id,
                "dirId": dir_id,
                "sourceSessionId": new_session_id,
                "defaultTaskId": new_task_id,
                "currentTaskId": new_task_id,
                "cursorVersion": 1,
                "createdAt": now_ts,
                "updatedAt": now_ts,
            });
            let link_id = format!("{new_shell_id}:{new_task_id}");
            tasks.run(
                &json!({"op":"set","kind":"task","id":new_task_id,"body":new_task.to_string()})
                    .to_string(),
            )?;
            tasks.run(
                &json!({"op":"set","kind":"shell","id":new_shell_id,"body":new_shell.to_string()})
                    .to_string(),
            )?;
            tasks.run(
                &json!({"op":"set","kind":"link","id":link_id,"body":json!({"shellId":new_shell_id,"taskId":new_task_id}).to_string()})
                    .to_string(),
            )?;
            let board_file = root.join("task_board.json");
            let mut board =
                multicc_core::task_domain::repository::read_board_snapshot(&board_file)?;
            if board.is_null() {
                board = multicc_core::task_domain::normalize::empty();
            }
            let explicit_title = body["title"]
                .as_str()
                .or_else(|| body["label"].as_str())
                .map(str::trim)
                .is_some_and(|s| !s.is_empty());
            if explicit_title {
                super::first_tasks::index_manual_title(&board_file, &mut board, &new_task)?;
            } else {
                super::first_tasks::index(&board_file, &mut board, &new_task)?;
            }
            tasks.mark_first_task_indexed(&new_task_id, &new_session_id)?;
            Ok(json!({
                "ok": true,
                "taskId": new_task_id,
                "sessionId": new_session_id,
                "url": format!("/air?task={new_task_id}"),
                "task": new_task,
                "shell": new_shell,
                "session": new_record,
                "forkedFromTaskId": task_id,
            }))
        }
        _ => Err("invalid task-shell registry operation".into()),
    }
}

fn response(value: Value) -> Result<Value, String> {
    match value["resultJson"].as_str() {
        Some(raw) => multicc_core::json_lenient::from_str(raw).map_err(|error| error.to_string()),
        None => Ok(value["result"].clone()),
    }
}

pub(super) fn supported(state: &Session) -> bool {
    let record = &state.stored.record;
    supported_cli(record)
        && store::text(record, "kind") == "chat"
        && !["gateway", "aux", "commander"].contains(&store::text(record, "type").as_str())
        && !["experimentalMode"]
            .iter()
            .any(|field| js::truthy_opt(record.get(field)))
        && (!js::truthy_opt(record.get("pendingCliHandoff"))
            || super::history::pending_checkpoint(record).is_some())
        && matches!(
            store::text(record, "workspaceState").as_str(),
            "" | "awake" | "planned"
        )
        && !store::text(record, "worktreePath").is_empty()
}

pub(super) fn supported_cli(record: &V) -> bool {
    store::is_claude(record)
        || (store::is_codex(record) && !super::codex_requires_provider_host(record))
        || (!store::is_codex(record) && store::is_supported_chat_cli(record))
}

fn missing_awake_workspace_error(
    directory: &Value,
    record: &V,
    declared: &Path,
    os_err: &std::io::Error,
) -> String {
    use crate::app::directory_list::WorkspaceError;
    if directory.is_null() {
        return WorkspaceError::directory_not_found(&store::text(record, "dirId")).to_task_rule();
    }
    let dir_name = directory["name"].as_str().unwrap_or("");
    let dir_path = directory["path"].as_str().unwrap_or("");
    if dir_path.is_empty() {
        return WorkspaceError::directory_path_missing(dir_name, "", os_err.to_string())
            .to_task_rule();
    }
    match Path::new(dir_path).canonicalize() {
        Err(dir_err) if dir_err.kind() == std::io::ErrorKind::PermissionDenied => {
            WorkspaceError::directory_permission_denied(dir_name, dir_path, dir_err.to_string())
                .to_task_rule()
        }
        Err(dir_err) => {
            WorkspaceError::directory_path_missing(dir_name, dir_path, dir_err.to_string())
                .to_task_rule()
        }
        Ok(repo) => {
            if os_err.kind() == std::io::ErrorKind::PermissionDenied {
                WorkspaceError::directory_permission_denied(dir_name, dir_path, os_err.to_string())
                    .to_task_rule()
            } else {
                WorkspaceError::worktree_missing(dir_name, &repo, declared, os_err.to_string())
                    .to_task_rule()
            }
        }
    }
}

pub(super) fn workspace_request(
    owner: &SessionRecords,
    id: &str,
    record: &V,
    cwd: &Path,
) -> Result<Value, String> {
    use crate::app::directory_list::WorkspaceError;
    let declared = PathBuf::from(store::text(record, "worktreePath"));
    if store::text(record, "workspaceState") == "planned" {
        if js::truthy_opt(record.get("workspaceOwnerSessionId"))
            || Path::new(id).file_name().and_then(|name| name.to_str()) != Some(id)
        {
            return Err("workspace_identity_conflict".into());
        }
        let directory = read_directory(owner, record)?;
        if directory.is_null() {
            return Err(
                WorkspaceError::directory_not_found(&store::text(record, "dirId")).to_task_rule(),
            );
        }
        let dir_name = directory["name"].as_str().unwrap_or("");
        let raw_base = directory["path"].as_str().unwrap_or("");
        if raw_base.is_empty() {
            return Err(WorkspaceError::directory_path_missing(
                dir_name,
                "",
                "workspace_directory_path_missing",
            )
            .to_task_rule());
        }
        let base = PathBuf::from(raw_base);
        let repo = base.canonicalize().map_err(|err| {
            let ws_err = if err.kind() == std::io::ErrorKind::PermissionDenied {
                WorkspaceError::directory_permission_denied(dir_name, raw_base, err.to_string())
            } else {
                WorkspaceError::directory_path_missing(dir_name, raw_base, err.to_string())
            };
            ws_err.to_task_rule()
        })?;
        let subdir = multicc_core::docs_memory_routes::WORKTREE_SUBDIR;
        let target = repo.join(subdir).join(id);
        let branch = format!("multicc/{id}");
        if (declared != target && declared != base.join(subdir).join(id))
            || store::text(record, "branch") != branch
        {
            return Err("workspace_identity_conflict".into());
        }
        let base_ref = directory["baseBranch"]
            .as_str()
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                WorkspaceError::base_branch_missing(
                    dir_name,
                    &repo,
                    "",
                    "directory baseBranch missing",
                )
                .to_task_rule()
            })?;
        let source =
            optional_base_commit(record)?.unwrap_or_else(|| format!("refs/heads/{base_ref}"));
        return Ok(
            json!({"sessionId":id,"dirId":directory["id"],"dirName":dir_name,"path":target,
            "repo":repo,"branch":branch,"baseRef":base_ref,"source":source}),
        );
    }
    let directory = read_directory(owner, record).unwrap_or(Value::Null);
    let expected = declared
        .canonicalize()
        .map_err(|error| missing_awake_workspace_error(&directory, record, &declared, &error))?;
    let cwd = cwd
        .canonicalize()
        .map_err(|error| missing_awake_workspace_error(&directory, record, cwd, &error))?;
    if cwd != expected || !cwd.is_dir() {
        return Err("workspace_admission_required".into());
    }
    let owner_id =
        store::optional_text(record, "workspaceOwnerSessionId").unwrap_or_else(|| id.to_owned());
    let branch =
        store::optional_text(record, "branch").unwrap_or_else(|| format!("multicc/{owner_id}"));
    let base_ref = directory["baseBranch"]
        .as_str()
        .filter(|value| !value.is_empty())
        .unwrap_or("main");
    Ok(json!({
        "sessionId": id,
        "ownerId": owner_id,
        "dirId": js::to_serde(record)["dirId"],
        "path": cwd,
        "branch": branch,
        "baseRef": base_ref,
        "now": now(),
    }))
}

fn optional_base_commit(record: &V) -> Result<Option<String>, String> {
    let commit = store::optional_text(record, "workspaceBaseCommit");
    if commit.as_ref().is_some_and(|commit| {
        !matches!(commit.len(), 40 | 64) || !commit.bytes().all(|part| part.is_ascii_hexdigit())
    }) {
        return Err("workspace_invalid_base_commit".into());
    }
    Ok(commit)
}

pub(super) fn read_directory(owner: &SessionRecords, record: &V) -> Result<Value, String> {
    match record.get("dirId") {
        Some(V::String(id)) => Ok(owner
            .directory(id)?
            .as_ref()
            .map_or(Value::Null, js::to_serde)),
        _ => Ok(Value::Null),
    }
}

pub(super) async fn linked_target(
    app: &App,
    shell: &str,
    id: &str,
    intent: Intent,
) -> Result<(String, String), String> {
    let owner = app.session_records()?;
    let (root, shell, id) = (app.data_root.clone(), shell.to_owned(), id.to_owned());
    blocking(move || {
        let all = store::records(&owner)?;
        TaskStore::linked_chat_target(
            &root.join("task-shells.sqlite"),
            &shell,
            &id,
            |id, directory| store::session_in_directory(&all, id, directory),
            intent,
        )
    })
    .await
}

pub(super) struct AdmittedReceipt {
    pub notification: Value,
    pub queue_frame: Option<V>,
}

impl Default for AdmittedReceipt {
    fn default() -> Self {
        Self {
            notification: Value::Null,
            queue_frame: None,
        }
    }
}

pub(super) struct SubmitOutcome {
    pub frame: V,
    pub queue_frame: Option<V>,
    pub sync_frames: Vec<V>,
}

impl SubmitOutcome {
    pub(super) fn frame(frame: V) -> Self {
        Self {
            frame,
            queue_frame: None,
            sync_frames: Vec::new(),
        }
    }
}

pub(super) async fn submit(
    app: &Arc<App>,
    id: &str,
    session: &Mutex<Session>,
    route: ShellRoute<'_>,
    message: &V,
    control_task: Option<&str>,
) -> SubmitOutcome {
    let client_id = message.get("clientMsgId").cloned().unwrap_or(V::Undefined);
    let intent = chat::intent(message);
    if intent != Intent::Cancel {
        if let Err(error) = super::air_workspace::restore(app, id).await {
            return SubmitOutcome::frame(submit_error(&error.code, &error.message, &client_id));
        }
    }
    let _lifecycle = app.native_chat.lock_lifecycle(id).await;
    let mut state = session.lock().await;
    if let Err(error) = lifecycle::refresh_chat(app, id, &mut state).await {
        return SubmitOutcome::frame(submit_error(
            "session_state_unavailable",
            &error,
            &client_id,
        ));
    }
    if state
        .active
        .as_ref()
        .is_some_and(|turn| turn.unverified_stop)
    {
        drop(state);
        let _ = super::reconcile_unverified_stop_locked(app, id, session).await;
        state = session.lock().await;
    }
    let owner = match app.session_records() {
        Ok(owner) => owner,
        Err(error) => {
            return SubmitOutcome::frame(submit_error(
                "session_state_unavailable",
                &error,
                &client_id,
            ));
        }
    };
    if !supported(&state) {
        let cli = store::cli(&state.stored.record);
        let detail = if !supported_cli(&state.stored.record) {
            format!("Task shell delivery is unavailable (unsupported cli: {cli})")
        } else {
            "Task shell delivery is unavailable".into()
        };
        return SubmitOutcome::frame(submit_error("chat_route_unavailable", &detail, &client_id));
    }
    let id = id.to_owned();
    let shell = route.id.map(ToOwned::to_owned);
    let control_task = control_task.map(ToOwned::to_owned);
    let latest_turn = super::frames::latest_turn_id(&state.stored);
    let mut active = json!({"busy":state.active.is_some(),
        "turnId":state.active.as_ref().map(|turn| &turn.id),
        "taskId":state.active.as_ref().and_then(|turn| turn.task.as_ref()),
        "latestTurnId":latest_turn
    });
    let root = app.data_root.clone();
    if matches!(intent, Intent::Work | Intent::Answer) {
        if let Err(error) = Provider::load(app, &state.stored.record, None).await {
            return SubmitOutcome::frame(submit_error(
                "chat_provider_unavailable",
                &error,
                &client_id,
            ));
        }
    }
    let submit_root = root.clone();
    let scheduler = app.orchestration.clone();
    let cwd = state.stored.cwd.clone();
    let record = state.stored.record.clone();
    let message = message.clone();
    let execution = id.clone();
    let result = blocking(move || {
        let id = execution;
        let workspace = workspace_request(&owner, &id, &record, &cwd)?;
        let mut tasks = task_store(&submit_root)?;
        if workspace["repo"].is_null() {
            tasks.ensure_resident_chat_workspace(&workspace)?;
        }
        let board = multicc_core::task_domain::repository::read_board_snapshot(
            &submit_root.join("task_board.json"),
        )?;
        let directory = read_directory(&owner, &record)?;
        if intent == Intent::Answer {
            let question = super::question::read(&submit_root, &id, &record)?;
            let current = question.category.get("userInputSignalTurnId");
            if !multicc_core::js::truthy_opt(current) || current == question.pending.get("turnId") {
                active["pending"] = js::to_serde(&question.pending);
                active["turnId"] = active["pending"]["turnId"].clone();
            }
        }
        let record = js::to_serde(&record);
        let reserved = tasks.reserve_native_chat_input(
            shell.as_deref(),
            &id,
            &json!({"record":record,"directory":directory,"board":board,"state":active,"controlTaskId":control_task}),
            &message,
        )?;
        let receipt = &reserved["receipt"];
        let admitted = admit_receipt(&scheduler, &submit_root, &id, &record, receipt)?;
        Ok((receipt.clone(), admitted))
    })
    .await;
    let mut queue_frame = None;
    let mut sync_frames = Vec::new();
    let err_client_id = client_id.clone();
    let result = match result {
        Ok((receipt, admitted)) => {
            if !admitted.notification.is_null() {
                app.native_chat
                    .publish(&id, super::value(admitted.notification), false);
            }
            queue_frame = admitted.queue_frame;
            let mut already_ended_cancel = false;
            let requested_cancel_turn = (intent == Intent::Cancel)
                .then(|| receipt["payload"]["turnId"].as_str().map(ToOwned::to_owned))
                .flatten();
            if intent == Intent::Cancel && receipt["status"] != "accepted" {
                match state.active.as_mut() {
                    Some(active)
                        if requested_cancel_turn.as_deref() == Some(active.id.as_str()) =>
                    {
                        match active.request_cancel() {
                            super::CancelSignal::Signalled
                            | super::CancelSignal::AlreadyCancelling => {}
                            super::CancelSignal::AlreadyEnded => {
                                already_ended_cancel = true;
                            }
                        }
                    }
                    Some(_) => {
                        let receipt_id = receipt["id"].as_str().unwrap_or_default().to_owned();
                        if !receipt_id.is_empty() {
                            let detail = json!({
                                "code":"stale_control",
                                "message":"The task has moved to another turn",
                                "status":409
                            });
                            let reject_root = root.clone();
                            let _ = blocking(move || {
                                task_store(&reject_root)?
                                    .settle_receipt(&json!({"receiptId":receipt_id,"error":detail}))
                            })
                            .await;
                        }
                        return SubmitOutcome::frame(
                            chat::Rejection::new(
                                "stale_control",
                                "The task has moved to another turn",
                            )
                            .frame(client_id),
                        );
                    }
                    None => {
                        already_ended_cancel = true;
                    }
                }
            }
            let sync_root = root.clone();
            let sync_id = id.clone();
            let sync_record = already_ended_cancel.then(|| state.stored.record.clone());
            let settled = blocking(move || {
                let receipt_id = required(&receipt, "id")?;
                let settled = task_store(&root)?
                    .settle_receipt(&json!({"receiptId":receipt_id,"sessionId":id}))?;
                let frame = chat::routed_frame(
                    required(&receipt, "shellId")?,
                    receipt_id,
                    required(&receipt, "taskId")?,
                    &id,
                    required(&settled["result"], "decision")?,
                    client_id,
                );
                let sync_snapshot = if let Some(record) = sync_record {
                    let orchestration_file = sync_root.join("orchestration.sqlite");
                    orchestration_store::chat_connect_snapshot(&orchestration_file, &sync_id)
                        .ok()
                        .and_then(|(saved_question, _queue, schedule_truth)| {
                            let question =
                                super::question::from_saved(&record, saved_question).ok()?;
                            Some((schedule_truth, question.category))
                        })
                } else {
                    None
                };
                Ok((frame, sync_snapshot))
            })
            .await;
            match settled {
                Ok((frame, sync_snapshot)) => {
                    if already_ended_cancel {
                        let mut end_frame = json!({"type":"stream_end"});
                        if let Some(turn_id) = requested_cancel_turn.as_deref() {
                            end_frame["turnId"] = json!(turn_id);
                        }
                        sync_frames.push(super::value(end_frame));
                        let (schedule_truth, work_category) = match sync_snapshot {
                            Some((schedule_truth, category)) => (schedule_truth, Some(category)),
                            None => (None, None),
                        };
                        if let Some(seed) = super::frames::reconciled_task_state_seed(
                            &state.stored,
                            schedule_truth.as_ref(),
                            work_category.as_ref(),
                            false,
                        ) {
                            sync_frames.push(seed);
                        }
                    }
                    Ok(frame)
                }
                Err(error) => Err(error),
            }
        }
        Err(error) => Err(error),
    };
    match result {
        Ok(frame) => SubmitOutcome {
            frame,
            queue_frame,
            sync_frames,
        },
        Err(error) => {
            SubmitOutcome::frame(attach_submit_client(delivery_error(&error), &err_client_id))
        }
    }
}

fn attach_submit_client(mut frame: V, client_id: &V) -> V {
    quota_guard::set(&mut frame, "notDelivered", V::Bool(true));
    if matches!(client_id, V::String(text) if !text.is_empty()) {
        quota_guard::set(&mut frame, "clientMsgId", client_id.clone());
    }
    frame
}

fn submit_error(code: &str, detail: &str, client_id: &V) -> V {
    attach_submit_client(error_frame(code, detail), client_id)
}

pub(super) fn delivery_error(error: &str) -> V {
    delivery_error_with_fallback("task_shell_failed", error)
}

fn delivery_error_with_fallback(fallback_code: &str, error: &str) -> V {
    let fault = error
        .strip_prefix("TASK_RULE:")
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok());
    if let Some(fault) = fault {
        if let Some(code) = fault["code"].as_str() {
            return error_frame(code, fault["message"].as_str().unwrap_or(code));
        }
    }
    error_frame(fallback_code, error)
}

fn task_rule_code(error: &str) -> Option<String> {
    error
        .strip_prefix("TASK_RULE:")
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .and_then(|fault| fault["code"].as_str().map(ToOwned::to_owned))
}

pub(super) fn admit_queue(queue: &mut OwnerClient, request: String) -> Result<Value, String> {
    let mut input = json!({"requestJson":request});
    for retry in 0..=4 {
        input["expectedRevision"] =
            queue.request("info", &Value::Null)?["state"]["revision"].clone();
        input["now"] = json!(now());
        match queue.request("scheduleAdmit", &input) {
            Err(error) if retry < 4 && error.starts_with("ORCHESTRATION_SQLITE_CONFLICT:") => {}
            result => return response(result?),
        }
    }
    unreachable!("the last admission returns its result")
}

fn is_unattended_recovery_receipt(receipt_id: &str, payload: &Value) -> bool {
    payload["clientMsgId"]
        .as_str()
        .is_some_and(|id| id.starts_with("unattended-recovery:"))
        || receipt_id.starts_with("unattended-recovery:")
}

pub(super) fn admit_receipt(
    scheduler: &Scheduler,
    root: &Path,
    session: &str,
    record: &Value,
    receipt: &Value,
) -> Result<AdmittedReceipt, String> {
    if receipt["status"] == "accepted" || receipt["payload"]["intent"] == "cancel" {
        return Ok(AdmittedReceipt::default());
    }
    let receipt_id = required(receipt, "id")?;
    let task_id = required(receipt, "taskId")?;
    let payload = &receipt["payload"];
    let source = receipt["systemSource"].as_str().unwrap_or("task-shell");
    let mut tasks = task_store(root)?;
    let role = tasks.delivery_role_prompt(receipt)?;
    let mut request = json!({"sessionId":session,"text":payload["text"],"source":"task-shell",
        "idempotencyKey":receipt_id,"hostAdmission":true,"initialState":{
            "pendingQuestion":record["taskState"]["pendingUserInput"],"activeTurn":null,
            "category":{"classifyState":record["taskState"]["classifyState"]}},
        "options":{"taskId":task_id,"taskSource":source,"taskStart":payload["intent"] == "work",
            "taskShellReceiptId":receipt_id,"clientMsgId":receipt_id,"nativeShellWork":true,
            "originContinue":true,"rolePrompt":role}});
    if source == "unattended" {
        request["options"]["unattendedSystem"] = Value::Bool(true);
        // A fault-continue delivery is the session's recovery message, not
        // ordinary automatic continuation: `select_queued` refuses to admit
        // ordinary unattended work while a fault (E) is unresolved, so without
        // this flag the queued recovery entry can never be claimed and the
        // FIFO wedges until a human stops unattended mode. The runtime stamps
        // recovery deliveries with an `unattended-recovery:` clientMsgId on
        // `payload.clientMsgId` (while `receipt.id` is `sr_<hash>`).
        if is_unattended_recovery_receipt(receipt_id, payload) {
            request["options"]["unattendedRecovery"] = Value::Bool(true);
        }
    }
    if payload["intent"] != "work" {
        request["options"]["taskShellControl"] =
            json!({"intent":payload["intent"],"turnId":payload["turnId"]});
    }
    if payload["intent"] == "answer" {
        request["options"]["userInputRequestId"] = payload["requestId"].clone();
        if receipt["supervisorAnswer"] == true {
            request["options"]["supervisorAnswer"] = Value::Bool(true);
        }
    }
    let admitted = scheduler.with(|owner| admit_queue(owner, request.to_string()))?;
    if admitted["ok"] != true {
        let code = required(&admitted, "code")?;
        tasks.settle_receipt(&json!({"receiptId":receipt_id,"error":{"code":code}}))?;
        return Err(format!(
            "TASK_RULE:{}",
            json!({"code":code,"message":if code == "stale_control" { "The question is no longer pending" } else { code },"status":409})
        ));
    }
    let queue_frame = admitted_queue_frame(&admitted, receipt);
    Ok(AdmittedReceipt {
        notification: admitted["notification"].clone(),
        queue_frame,
    })
}

fn admitted_queue_frame(admitted: &Value, receipt: &Value) -> Option<V> {
    if admitted["duplicate"] == true || admitted["answerConsumed"].is_object() {
        return None;
    }
    let queued = admitted["queued"] == true;
    // Only broadcast an admission `session_queue` frame when the message
    // actually queues in the FIFO (e.g. session busy, frozen, or behind other
    // queued work). Idle immediate admissions proceed straight to `wake()` and
    // emit `chat_msg_meta` / `stream_start` without an extra queue frame.
    if !queued {
        return None;
    }
    let schedule = admitted.get("schedule")?.as_object()?;
    let items = schedule.get("queued").cloned().unwrap_or_else(|| json!([]));
    let position = admitted["position"].as_u64().filter(|p| *p > 0);
    let entry_id = admitted["entry"]["id"].as_str().map(ToOwned::to_owned);
    let client_msg_id = receipt["id"].as_str().map(ToOwned::to_owned);
    let message = receipt["payload"]["text"].as_str().unwrap_or("");
    Some(super::value(json!({
        "type": "session_queue",
        "event": "queued",
        "state": schedule.get("state").cloned().unwrap_or_else(|| json!("idle")),
        "freezeReason": schedule.get("freezeReason").cloned().unwrap_or(Value::Null),
        "active": schedule.get("active").cloned().unwrap_or(Value::Null),
        "items": items,
        "queued": true,
        "queuePosition": position,
        "entryId": entry_id,
        "clientMsgId": client_msg_id,
        "message": message,
    })))
}

/// pump 在几个闸门处本来就设计成静默退出（draining / lifecycle 占用 / 车道不受
/// 支持 / claim 认为没活）。但如果退出时 FIFO 里还有 pending 行，队列就会停摆到
/// 下一条用户消息或 gateway 重启为止（2026-12-05 实例：tsk_2e2f536f 的消息在
/// settle 后没人认领、重启恢复又只认 claude 会话，卡了一个半小时无迹可查）。
/// 退出前留一行 stderr，让「FIFO 不自动跟上」下次有迹可查。
fn log_stalled_pump(app: &App, id: &str, reason: &str) {
    let root = app.data_root.clone();
    let session = id.to_owned();
    let label = id.to_owned();
    let why = reason.to_owned();
    tokio::spawn(async move {
        let pending = blocking(move || {
            let frame = orchestration_store::chat_queue_snapshot(
                &root.join("orchestration.sqlite"),
                &session,
            )
            .map_err(|error| error.to_string())?;
            let count = match frame.get("items") {
                Some(V::Array(items)) => items.len(),
                _ => 0,
            };
            Ok(count)
        })
        .await
        .unwrap_or(0);
        if pending > 0 {
            eprintln!(
                "[multicc-gateway] chat pump stopped with pending FIFO ({label}): {why}, {pending} queued; delivery waits for next message or restart"
            );
        }
    });
}

pub(super) async fn wake(app: &Arc<App>, id: &str, session: &Arc<Mutex<Session>>, task: String) {
    let _lifecycle = app.native_chat.lock_lifecycle(id).await;
    let mut state = session.lock().await;
    if !app
        .native_chat
        .draining
        .load(std::sync::atomic::Ordering::Acquire)
        && !state.shell_worker
        && state
            .active
            .as_ref()
            .is_some_and(|turn| turn.unverified_stop)
    {
        drop(state);
        let _ = super::reconcile_unverified_stop_locked(app, id, session).await;
        state = session.lock().await;
    }
    if app
        .native_chat
        .draining
        .load(std::sync::atomic::Ordering::Acquire)
        || state.shell_worker
        || state.active.is_some()
        || !lifecycle::available(&state)
    {
        return;
    }
    if let Err(error) = lifecycle::refresh_chat(app, id, &mut state).await {
        app.native_chat
            .publish(id, error_frame("session_state_unavailable", &error), false);
        return;
    }
    if !supported(&state) {
        return;
    }
    state.shell_worker = true;
    drop(state);
    let (app, id, session) = (Arc::clone(app), id.to_owned(), Arc::clone(session));
    tokio::spawn(async move {
        let worker = match random_id::prefixed_id("chat") {
            Ok(id) => id,
            Err(error) => {
                session.lock().await.shell_worker = false;
                app.native_chat.publish(
                    &id,
                    error_frame("internal_error", &error.to_string()),
                    false,
                );
                return;
            }
        };
        let mut deferrals = 0;
        loop {
            let mut state = session.lock().await;
            if app
                .native_chat
                .draining
                .load(std::sync::atomic::Ordering::Acquire)
                || !lifecycle::available(&state)
            {
                state.shell_worker = false;
                log_stalled_pump(
                    &app,
                    &id,
                    if app
                        .native_chat
                        .draining
                        .load(std::sync::atomic::Ordering::Acquire)
                    {
                        "gateway draining"
                    } else {
                        "session lifecycle busy"
                    },
                );
                return;
            }
            if let Err(error) = lifecycle::apply_pending(&app, &id, &mut state).await {
                state.shell_worker = false;
                app.native_chat.publish(
                    &id,
                    error_frame("session_state_unavailable", &error),
                    false,
                );
                return;
            }
            if !supported(&state) {
                state.shell_worker = false;
                log_stalled_pump(&app, &id, "session not supported by native shell pump");
                return;
            }
            if let Err(error) =
                super::turn_runtime::assert_idle(&app, &id, &state.stored.record).await
            {
                state.shell_worker = false;
                super::turn_runtime::publish_unverified(&app, &id, &error);
                return;
            }
            let next = claim(&app, &id, &task, &worker, &state.stored).await;
            let mut delivery = match next {
                Ok(Some(delivery)) => delivery,
                Ok(None) => {
                    state.shell_worker = false;
                    log_stalled_pump(&app, &id, "claim returned no entry");
                    return;
                }
                Err(error) => {
                    state.shell_worker = false;
                    app.native_chat
                        .publish(&id, error_frame("chat_claim_failed", &error), false);
                    return;
                }
            };
            if let Err(error) = delivery.bind_receipt(&app, &state.stored.record).await {
                let released = delivery.release(&error, false).await;
                let unconfirmed = released.is_err();
                app.native_chat.publish(
                    &id,
                    error_frame("chat_receipt_failed", &released.err().unwrap_or(error)),
                    false,
                );
                if unconfirmed {
                    state.shell_worker = false;
                    return;
                }
                continue;
            }
            if delivery.was_queued {
                publish_claimed_queue_event(&app, &id, &delivery, &mut state).await;
            }
            if state
                .resident_claude
                .as_ref()
                .is_some_and(|resident| resident.writer.is_none())
            {
                if let Err(error) = super::retire_claude_resident(&app, &id, &mut state).await {
                    let _ = delivery.release("writer_stop_unverified", true).await;
                    state.shell_worker = false;
                    super::turn_runtime::publish_unverified(&app, &id, &error);
                    return;
                }
            }
            let writer = match Writer::acquire(&app, &delivery, &mut state, &worker).await {
                Ok(writer) => writer,
                Err(error) => {
                    let defer = matches!(
                        error.as_str(),
                        "workspace_busy"
                            | "workspace_execution_capacity"
                            | "workspace_restore_capacity"
                            | "workspace_resident_capacity"
                    );
                    let release_reason = task_rule_code(&error);
                    let released = delivery
                        .release(release_reason.as_deref().unwrap_or(&error), defer)
                        .await;
                    if defer && released.is_ok() && deferrals < 30 {
                        deferrals += 1;
                        drop(state);
                        tokio::time::sleep(Duration::from_millis(1100)).await;
                        continue;
                    }
                    state.shell_worker = false;
                    let error = released.err().unwrap_or(error);
                    app.native_chat.publish(
                        &id,
                        delivery_error_with_fallback("chat_writer_unavailable", &error),
                        false,
                    );
                    return;
                }
            };
            deferrals = 0;
            let launched = prepare_turn(
                &app,
                &id,
                &mut state,
                &delivery.prompt,
                Some(&delivery.receipt),
                TurnInput::Shell(&delivery, &writer),
            )
            .await;
            drop(state);
            let completion = match launched {
                Ok(launched) => {
                    let end = run_turn(
                        &app,
                        &id,
                        &session,
                        launched,
                        &delivery.prompt,
                        Some((&writer, &delivery)),
                    )
                    .await;
                    let writer_result = if end.parked {
                        writer.park(&end).await
                    } else {
                        writer.stop(end.stopped, Some(&end)).await
                    };
                    match writer_result {
                        Ok(()) if end.stopped || end.parked => {
                            let completion = delivery.complete(&end).await;
                            if completion.is_ok() {
                                if end.parked {
                                    super::schedule_claude_resident_reap(
                                        &app, &id, &session, &end.id,
                                    );
                                }
                                end.report_unattended(&app, &id).await;
                            }
                            completion
                        }
                        Ok(()) => Err("writer_stop_unverified".into()),
                        Err(error) => Err(error),
                    }
                }
                Err((code, detail)) => {
                    if code != "resident_recycle_required" {
                        app.native_chat
                            .publish(&id, error_frame(code, &detail), false);
                    }
                    let mut state = session.lock().await;
                    if state.resident_claude.is_some() {
                        let retired = super::retire_claude_resident(&app, &id, &mut state).await;
                        drop(state);
                        match retired {
                            Ok(()) => {
                                delivery
                                    .release(code, code == "resident_recycle_required")
                                    .await
                            }
                            Err(error) => Err(error),
                        }
                    } else {
                        drop(state);
                        match writer.stop(true, None).await {
                            Ok(()) => delivery.release(code, false).await,
                            Err(error) => Err(error),
                        }
                    }
                }
            };
            if let Err(error) = completion {
                let unverified_turn = {
                    let mut state = session.lock().await;
                    state.shell_worker = false;
                    state
                        .active
                        .as_ref()
                        .filter(|active| active.unverified_stop)
                        .map(|active| active.id.clone())
                };
                app.native_chat
                    .publish(&id, error_frame("chat_completion_failed", &error), false);
                if let Some(turn_id) = unverified_turn {
                    super::spawn_unverified_reconciler(
                        Arc::clone(&app),
                        id.clone(),
                        Arc::clone(&session),
                        turn_id,
                    );
                }
                return;
            }
            publish_queue_snapshot(&app, &id).await;
        }
    });
}

/// Older gateways could clear the writer without completing the schedule.
/// Only the latest exchange can corroborate such a completion. Never send
/// transcript contents to the scheduler or search past an unfinished turn.
fn completed_delivery(messages: &[V]) -> Option<Value> {
    let row = messages
        .iter()
        .rev()
        .find(|row| super::is_role(row, "assistant") || super::is_role(row, "user"))?;
    let ended = multicc_core::task_state_reconcile::latest_success_assistant_ts_from_js(
        std::slice::from_ref(row),
    )?;
    Some(json!({
        "turnId":store::optional_text(row, "turnId")?,
        "taskId":store::optional_text(row, "taskId")?,
        "deliveryId":store::optional_text(row, "deliveryId")?,
        "endedAt":ended
    }))
}

async fn claim(
    app: &App,
    id: &str,
    task: &str,
    worker: &str,
    stored: &store::Stored,
) -> Result<Option<Delivery>, String> {
    let record = stored.record.clone();
    let completed = completed_delivery(&stored.messages);
    let (root, id, task, worker) = (
        app.data_root.clone(),
        id.to_owned(),
        task.to_owned(),
        worker.to_owned(),
    );
    let owner = app.session_records()?;
    let scheduler = app.orchestration.clone();
    blocking(move || {
        let current_task = task_store(&root)?.chat_task_for_session(&id)?;
        if current_task["id"] != task {
            return Ok(None);
        }
        let mut facts = super::question::read(&root, &id, &record)?;
        // Overlay fresh `unattended` state from session records so HTTP stop/clear/start
        // updates are visible to `scheduleClaimChat` even when `orchestration_session_work_state`
        // already has an older row.
        let fresh_unattended = store::records(&owner)
            .ok()
            .and_then(|all| store::lookup(&all, &id).and_then(|r| r.get("unattended")).cloned())
            .or_else(|| record.get("unattended").cloned())
            .unwrap_or(V::Null);
        quota_guard::set(&mut facts.category, "unattended", fresh_unattended);
        let picked = scheduler.request_blocking(
            "scheduleClaimChat",
            &json!({
                "sessionId":id,"taskId":task,"workerId":worker,"at":now(),"standalone":true,
                "completedDelivery":completed,
                "initial":{"category":js::to_serde(&facts.category),"pendingQuestion":js::to_serde(&facts.pending)}
            }),
        )?;
        if picked.is_null() {
            return Ok(None);
        }
        let payload: Value =
            multicc_core::json_lenient::from_str(required(&picked, "payloadJson")?)
                .map_err(|error| error.to_string())?;
        let options = &payload["options"];
        let entry = required(&picked, "entryId")?.to_owned();
        let dispatch = payload["type"] == "dispatch.request";
        let shell_receipt = options["taskShellReceiptId"].as_str()
            .or_else(|| payload["taskShellReceiptId"].as_str()).map(ToOwned::to_owned);
        let client = payload["clientMsgId"].as_str()
            .or_else(|| options["clientMsgId"].as_str())
            .filter(|text| !text.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| shell_receipt.clone())
            .unwrap_or_else(|| entry.clone());
        let was_queued = payload.get("activeEntryId").is_some_and(Value::is_string);
        let prompt = if dispatch || payload["type"] == "session.work" {
            required(&payload, "message")?
        } else {
            required(&payload, "deliveryText")?
        };
        let origin_dispatch = if dispatch { Some(required(&payload, "operationId")?.into()) } else { None };
        Ok(Some(Delivery {
            root,
            scheduler,
            id,
            task,
            entry,
            token: required(&picked, "leaseToken")?.into(),
            attempt: picked["attempt"].clone(),
            receipt: client,
            shell_receipt,
            was_queued,
            origin_dispatch,
            answer: options["userInputRequestId"].is_string(),
            user_answer_id: options["userInputRequestId"].as_str()
                .filter(|_| !dispatch && options["supervisorAnswer"] != true
                    && options["taskShellControl"]["intent"] == "answer")
                .map(str::to_owned),
            task_start: if dispatch { payload["taskStart"] == true } else { !options["userInputRequestId"].is_string() },
            source: payload["taskSource"].as_str().or(options["taskSource"].as_str())
                .or(payload["source"].as_str()).unwrap_or("orchestration").into(),
            role_prompt: options["rolePrompt"]
                .as_str()
                .filter(|text| !text.is_empty())
                .map(ToOwned::to_owned),
            prompt: prompt.into(),
        }))
    })
    .await
}

#[derive(Clone)]
pub(super) struct Delivery {
    root: PathBuf,
    scheduler: Scheduler,
    id: String,
    pub task: String,
    pub entry: String,
    token: String,
    attempt: Value,
    pub receipt: String,
    shell_receipt: Option<String>,
    pub was_queued: bool,
    pub(super) origin_dispatch: Option<String>,
    pub(super) task_start: bool,
    pub(super) source: String,
    pub prompt: String,
    pub answer: bool,
    pub user_answer_id: Option<String>,
    pub role_prompt: Option<String>,
}

impl Delivery {
    pub(super) fn shell_receipt(&self) -> Option<&str> {
        self.shell_receipt.as_deref()
    }

    async fn bind_receipt(&mut self, app: &App, record: &V) -> Result<(), String> {
        if self.shell_receipt.is_some() {
            return Ok(());
        }
        let root = self.root.clone();
        let owner = app.session_records()?;
        let (execution, task, entry, prompt) = (
            self.id.clone(),
            self.task.clone(),
            self.entry.clone(),
            self.prompt.clone(),
        );
        let record = record.clone();
        let (receipt, role) = blocking(move || {
            use sha2::{Digest, Sha256};
            let mut tasks = task_store(&root)?;
            let task = tasks.delivery_record("task", &task)?;
            let shell_id = required(&task, "ownerShellId")?;
            if task["sessionId"] != execution
                || task["id"] != store::text(&record, "taskBoundTaskId")
            {
                return Err("execution_identity_conflict".into());
            }
            let raw = js::from_serde(&json!({
                "clientMsgId":format!("orchestration_{:x}",Sha256::digest(entry.as_bytes())),
                "taskId":task["id"],"text":prompt,
            }));
            let board = multicc_core::task_domain::repository::read_board_snapshot(
                &root.join("task_board.json"),
            )?;
            let directory = read_directory(&owner, &record)?;
            let prepared = tasks.reserve_scheduler_chat_input(
                &json!({
                    "shellId":shell_id,"state":{"busy":false},"board":board,
                    "directory":directory,"record":js::to_serde(&record),
                    "delivery":{"taskIdentityLocked":true},"estimatedTokens":0,
                }),
                &raw,
            )?;
            let receipt = &prepared["receipt"];
            let receipt_id = required(receipt, "id")?;
            tasks.settle_receipt(&json!({"receiptId":receipt_id,"sessionId":execution}))?;
            let role = tasks.delivery_role_prompt(receipt)?;
            Ok((
                receipt_id.to_owned(),
                role.as_str()
                    .filter(|role| !role.is_empty())
                    .map(ToOwned::to_owned),
            ))
        })
        .await?;
        self.receipt.clone_from(&receipt);
        self.shell_receipt = Some(receipt);
        self.role_prompt = role;
        Ok(())
    }

    pub async fn reference_seed(
        &self,
        first: bool,
        skip_own_snapshot: bool,
    ) -> Result<String, String> {
        if !first {
            return Ok(String::new());
        }
        let (root, task, session) = (self.root.clone(), self.task.clone(), self.id.clone());
        let receipt_id = self.shell_receipt.clone();
        blocking(move || {
            let mut tasks = task_store(&root)?;
            let seed = tasks.shell_context_seed(&task, true, "", || {
                if skip_own_snapshot {
                    Ok(multicc_core::js::JsValue::Null)
                } else {
                    store::session_snapshot(&root, &session, &task, None)
                }
            })?;
            let Some(receipt_id) = receipt_id else {
                return Ok(seed);
            };
            let record = tasks.delivery_record("task", &task)?;
            let mut receipt = tasks.delivery_record("receipt", &receipt_id)?;
            receipt["contextSeedSnapshotIds"] =
                record.get("snapshotIds").cloned().unwrap_or(json!([]));
            tasks.run(
                &json!({"op":"set","kind":"receipt","id":receipt_id,"body":receipt.to_string()})
                    .to_string(),
            )?;
            Ok(seed)
        })
        .await
    }

    async fn change(&self, op: &'static str, mut input: Value) -> Result<Value, String> {
        let at = now();
        input["standalone"] = json!(true);
        input["sessionId"] = json!(self.id);
        input["entryId"] = json!(self.entry);
        input["leaseToken"] = json!(self.token);
        input["at"] = json!(at);
        input["updatedAt"] = json!(at);
        self.scheduler.request(op, input).await
    }

    pub async fn handoff(&self) -> Result<Value, String> {
        let result = response(self.change("scheduleHandoff", json!({})).await?)?;
        if result["acknowledged"]["ok"] != true {
            return Err(required(&result["acknowledged"], "code")?.into());
        }
        Ok(result["started"].clone())
    }

    /// Builds an authoritative `session_queue` transition frame from the
    /// scheduler's `public_schedule` snapshot (`scheduleHandoff` / `claimed`).
    /// Carries `entryId`, `clientMsgId`, and `message` uniformly across every
    /// CLI so Web and Flutter clients can commit the user bubble and update
    /// the FIFO dock without relying on CLI-specific hacks.
    pub(super) fn queue_event_frame(
        &self,
        event: &str,
        schedule: &Value,
        queued: Option<bool>,
    ) -> V {
        let items = schedule.get("queued").cloned().unwrap_or_else(|| json!([]));
        let mut payload = json!({
            "type": "session_queue",
            "event": event,
            "state": schedule.get("state").cloned().unwrap_or_else(|| json!("running")),
            "freezeReason": schedule.get("freezeReason").cloned().unwrap_or(Value::Null),
            "active": schedule.get("active").cloned().unwrap_or(Value::Null),
            "items": items,
            "entryId": self.entry,
            "taskId": self.task,
            "clientMsgId": self.receipt,
            "message": self.prompt,
        });
        if let Some(flag) = queued {
            payload["queued"] = json!(flag);
        }
        super::value(payload)
    }

    async fn release(&self, reason: &str, defer: bool) -> Result<(), String> {
        let released = self
            .change(
                "scheduleReleaseChat",
                json!({"reason":reason,"defer":defer}),
            )
            .await;
        match released {
            Err(error) if !defer && error.contains("active_delivery_mismatch") => {
                // A transcript handoff can succeed before turn setup fails.
                // The caller has already released the writer without a child.
                self.complete_outcome(
                    "failed",
                    None,
                    None,
                    json!({
                        "status":"failed","source":"dispatch_start_failed","error":reason,
                    }),
                )
                .await
            }
            result => result.map(|_| ()),
        }
    }

    pub(super) async fn complete(&self, end: &TurnEnd) -> Result<(), String> {
        let status = match end.phase {
            "succeeded" | "waiting" => "completed",
            "released" => "cancelled",
            _ => "failed",
        };
        let failed = status == "failed";
        // A genuinely failed turn is reported as `turn_failed`, never as the
        // bare `turn_end` that the scheduler rewrites into
        // `missing_dispatch_slave`: that rewrite would hide the real upstream
        // cause behind "the dispatched turn ended without calling
        // dispatch_slave" and leave the Master unable to decide on a retry.
        let mut outcome = json!({
            "status":status,"text":end.text,"turnId":end.id,
            "source": if failed { "turn_failed" } else { "turn_end" },
        });
        if end.phase == "waiting" {
            outcome["waitingForUser"] = json!(true);
        }
        if failed {
            outcome = Self::describe_failure(outcome, end);
        }
        self.complete_outcome(end.phase, end.awaiting.as_deref(), Some(&end.id), outcome)
            .await
    }

    /// Lifts the turn's failure facts into the dispatch result so an async
    /// Master can route on them (`errorCategory` / `retryable` / `providerId`)
    /// instead of parsing free text. `apiError` keeps the full typed object.
    fn describe_failure(mut outcome: Value, end: &TurnEnd) -> Value {
        let failure = end.failure.clone().unwrap_or(Value::Null);
        let message = failure["message"]
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .or_else(|| Some(end.text.trim()).filter(|text| !text.is_empty()))
            .unwrap_or("the dispatched turn failed without a reported reason");
        outcome["error"] = json!(message);
        let api_error = &failure["apiError"];
        if !api_error.is_object() {
            return outcome;
        }
        for (field, source) in [
            ("errorCategory", "category"),
            ("errorCode", "code"),
            ("httpStatus", "httpStatus"),
            ("retryable", "retryable"),
            ("retryAfterMs", "retryAfterMs"),
            ("providerId", "providerId"),
            ("providerName", "providerName"),
            ("cli", "provider"),
        ] {
            if !api_error[source].is_null() {
                outcome[field] = api_error[source].clone();
            }
        }
        outcome["apiError"] = api_error.clone();
        outcome
    }

    async fn complete_outcome(
        &self,
        phase: &str,
        awaiting: Option<&str>,
        writer_turn: Option<&str>,
        outcome: Value,
    ) -> Result<(), String> {
        let classify_state =
            super::turn_finalization::classify_and_run_state(phase, awaiting.is_some(), None).0;
        let mut command = json!({
            "expectedTaskIdJson":json!(self.task).to_string(),
            "expectedDeliveryId":self.entry,"expectedAttempt":self.attempt,
            "dispatchOutcome":outcome,
            "reasonJson":json!(phase).to_string(),"awaitingRequestIdJson":json!(awaiting).to_string(),
            "classifyStateJson":json!(classify_state).to_string()
        });
        if let Some(turn) = writer_turn {
            command["expectedNativeWriterTurnId"] = json!(turn);
        }
        let result = response(
            self.change("scheduleCompleteAtomicExperimental", command)
                .await?,
        )?;
        if result["ok"] != true {
            return Err(required(&result, "code")?.into());
        }
        self.scheduler.wake();
        Ok(())
    }
}

#[derive(Clone)]
pub(super) struct Writer {
    root: PathBuf,
    cwd: PathBuf,
    facts: Value,
}

impl Writer {
    async fn acquire(
        app: &App,
        delivery: &Delivery,
        state: &mut Session,
        worker: &str,
    ) -> Result<Self, String> {
        if let Some(writer) = state
            .resident_claude
            .as_ref()
            .and_then(|resident| resident.writer.as_ref())
        {
            return Ok(writer.clone());
        }
        let (root, id, entry, worker) = (
            delivery.root.clone(),
            delivery.id.clone(),
            delivery.entry.clone(),
            worker.to_owned(),
        );
        let (cwd, record) = (state.stored.cwd.clone(), state.stored.record.clone());
        let planned = store::text(&record, "workspaceState") == "planned";
        let _records = if planned {
            Some(app.native_chat.records.lock().await)
        } else {
            None
        };
        let owner = app.session_records()?;
        let (writer, updated) = blocking(move || {
            let mut request = workspace_request(&owner, &id, &record, &cwd)?;
            request["epoch"] = json!(worker);
            request["requestId"] = json!(entry);
            request["now"] = json!(now());
            for (field, env, default) in [
                ("executionLimit", "MULTICC_WORKSPACE_RUN_LIMIT", 64),
                ("residentLimit", "MULTICC_WORKSPACE_RESIDENT_LIMIT", 128),
                ("restoreLimit", "MULTICC_WORKSPACE_RESTORE_LIMIT", 2),
            ] {
                let n = match std::env::var(env) {
                    Ok(text) => text.parse::<u64>().map_err(|_| format!("invalid {env}"))?,
                    Err(_) => default,
                };
                request[field] = json!(n);
            }
            if !planned {
                let facts = task_store(&root)?.acquire_chat_writer(&request)?;
                return Ok((Self { root, facts, cwd }, None));
            }
            let mut tasks = task_store(&root)?;
            let lease = tasks.reserve_chat_materialization(&request)?;
            let cwd = PathBuf::from(required(&request, "path")?);
            let facts = match (|| {
                let repo = Path::new(required(&request, "repo")?);
                let base_ref = request["baseRef"].as_str().unwrap_or("");
                let dir_name = request["dirName"].as_str().unwrap_or("");
                let (head, common_dir) = multicc_core::worktree_sync::materialize_planned(
                    repo,
                    &cwd,
                    required(&request, "branch")?,
                    required(&request, "source")?,
                )
                .map_err(|raw| {
                    let ws_err = crate::app::directory_list::WorkspaceError::from_materialize_error(
                        dir_name, repo, base_ref, &cwd, raw,
                    );
                    eprintln!(
                        "[multicc-gateway] planned workspace materialize failed ({id}): {}: {}",
                        ws_err.code, ws_err.detail
                    );
                    ws_err.to_task_rule()
                })?;
                let observed = json!({"head":head,"commonDir":common_dir,"now":now()});
                tasks.activate_chat_materialization(&lease, &observed)
            })() {
                Ok(facts) => facts,
                Err(error) => {
                    tasks.workspace_transition(&json!({"workspaceId":lease["workspaceId"],"leaseId":lease["id"],
                        "epoch":lease["epoch"],"state":"released","now":now(),"fields":{"materializing":false}}))?;
                    return Err(error);
                }
            };
            let updated = match store::update_record(&owner, &id, |record| {
                quota_guard::set(record, "workspaceState", V::from("awake"));
                quota_guard::set(record, "worktreePath", V::from(cwd.to_string_lossy().as_ref()));
                quota_guard::set(record, "workspaceId", js::from_serde(&lease["workspaceId"]));
                quota_guard::set(record, "workspaceStateErrorCode", V::Null);
            }) {
                Ok(record) => record,
                Err(error) => {
                    tasks.finish_chat_writer(&facts, true, now(), None)?;
                    return Err(error);
                }
            };
            Ok((Self { root, facts, cwd }, Some(updated)))
        })
        .await?;
        if let Some(record) = updated {
            lifecycle::refresh_live(state, record, Some(writer.cwd.clone())).await;
        }
        Ok(writer)
    }

    pub(super) fn facts(&self) -> &Value {
        &self.facts
    }

    pub async fn started(
        &self,
        pid: Option<i32>,
        turn: &str,
        attempt: &str,
        delivery: &Delivery,
        resumed: bool,
    ) -> Result<(), String> {
        let (root, facts) = (self.root.clone(), self.facts.clone());
        let run = json!({"turnId":turn,"attemptId":attempt,"receiptId":delivery.shell_receipt,"taskId":delivery.task});
        blocking(move || {
            let mut tasks = task_store(&root)?;
            match pid {
                Some(pid) if resumed => {
                    let limit = match std::env::var("MULTICC_WORKSPACE_RUN_LIMIT") {
                        Ok(text) => text
                            .parse::<u64>()
                            .map_err(|_| "invalid MULTICC_WORKSPACE_RUN_LIMIT")?,
                        Err(_) => 64,
                    };
                    tasks.resume_parked_chat_writer(
                        &facts,
                        pid,
                        now(),
                        &run,
                        &json!({"executionLimit":limit}),
                    )
                }
                Some(pid) => tasks.start_chat_writer(&facts, pid, now(), &run),
                None => tasks.start_remote_chat_writer(&facts, now(), &run),
            }
        })
        .await
    }

    pub async fn restarted(
        &self,
        pid: Option<i32>,
        turn: &str,
        attempt: &str,
        delivery: &Delivery,
    ) -> Result<(), String> {
        let (root, facts) = (self.root.clone(), self.facts.clone());
        let run = json!({"turnId":turn,"attemptId":attempt,"receiptId":delivery.shell_receipt,"taskId":delivery.task});
        blocking(move || {
            let mut tasks = task_store(&root)?;
            match pid {
                Some(pid) => tasks.restart_chat_writer(&facts, pid, now(), &run),
                None => tasks.restart_remote_chat_writer(&facts, now(), &run),
            }
        })
        .await
    }

    pub(super) async fn stop(&self, stopped: bool, end: Option<&TurnEnd>) -> Result<(), String> {
        let (root, facts) = (self.root.clone(), self.facts.clone());
        let cwd = self.cwd.clone();
        let result = end.filter(|_| stopped).map(|end| json!({"turnId":end.id,"result":{
            "attemptId":end.attempt,"outcome":if end.phase == "released" { "cancelled" } else { end.phase },
            "resultDurable":end.phase == "succeeded","usageDurable":end.usage_durable,"pendingInput":end.awaiting.is_some()
        }}));
        blocking(move || {
            let result = result.map(|mut completion| {
                match code_revision::observe_revision(&cwd, code_revision::DEFAULT_MAX_BYTES, code_revision::DEFAULT_MAX_FILES, 0) {
                    Ok(code) => {
                        completion["code"] = json!({"repoId":code.repo_id,"head":code.head,"revision":code.revision,"dirty":code.dirty});
                        completion["error"] = Value::Null;
                    }
                    Err(error) => completion["error"] = json!(error),
                }
                completion
            });
            let mut tasks = task_store(&root)?;
            if stopped {
                let workspace = required(&facts, "workspaceId")?;
                let lease = tasks.delivery_record("workspace:lease", workspace)?;
                if lease["state"] == "released" && lease["id"] == facts["leaseId"]
                    && lease["sessionId"] == facts["sessionId"] && lease["generation"] == facts["generation"] {
                    return Ok(());
                }
            }
            tasks.finish_chat_writer(&facts, stopped, now(), result.as_ref())
        }).await
    }

    async fn park(&self, end: &TurnEnd) -> Result<(), String> {
        let (root, facts, cwd) = (self.root.clone(), self.facts.clone(), self.cwd.clone());
        let mut completion = json!({"turnId":end.id,"result":{
            "attemptId":end.attempt,"outcome":if end.phase == "released" { "cancelled" } else { end.phase },
            "resultDurable":end.phase == "succeeded","usageDurable":end.usage_durable,"pendingInput":end.awaiting.is_some()
        }});
        blocking(move || {
            match code_revision::observe_revision(&cwd, code_revision::DEFAULT_MAX_BYTES, code_revision::DEFAULT_MAX_FILES, 0) {
                Ok(code) => { completion["code"] = json!({"repoId":code.repo_id,"head":code.head,"revision":code.revision,"dirty":code.dirty}); completion["error"] = Value::Null; }
                Err(error) => completion["error"] = json!(error),
            }
            task_store(&root)?.park_chat_writer(&facts, now(), &completion)
        }).await
    }
}

pub(super) async fn publish_queue_snapshot(app: &App, id: &str) {
    let root = app.data_root.clone();
    let execution = id.to_owned();
    if let Ok(queue) = blocking(move || {
        orchestration_store::chat_queue_snapshot(&root.join("orchestration.sqlite"), &execution)
    })
    .await
    {
        if let Some(loaded) = app.native_chat.loaded(id).await {
            loaded.lock().await.last_queue_snapshot =
                Some(multicc_core::js::json_stringify_or_undefined(&queue));
        }
        app.native_chat.publish(id, queue, false);
    }
}

async fn publish_claimed_queue_event(
    app: &App,
    id: &str,
    delivery: &Delivery,
    state: &mut super::Session,
) {
    let root = app.data_root.clone();
    let execution = id.to_owned();
    if let Ok(mut queue) = blocking(move || {
        orchestration_store::chat_queue_snapshot(&root.join("orchestration.sqlite"), &execution)
    })
    .await
    {
        state.last_queue_snapshot = Some(multicc_core::js::json_stringify_or_undefined(&queue));
        quota_guard::set(&mut queue, "event", V::from("claimed"));
        quota_guard::set(&mut queue, "entryId", V::from(delivery.entry.as_str()));
        quota_guard::set(&mut queue, "taskId", V::from(delivery.task.as_str()));
        quota_guard::set(
            &mut queue,
            "clientMsgId",
            V::from(delivery.receipt.as_str()),
        );
        quota_guard::set(&mut queue, "message", V::from(delivery.prompt.as_str()));
        app.native_chat.publish(id, queue, false);
    }
}

fn required<'a>(value: &'a Value, field: &str) -> Result<&'a str, String> {
    value[field]
        .as_str()
        .filter(|text| !text.is_empty())
        .ok_or_else(|| format!("missing {field}"))
}

pub(super) async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| error.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_latest_finished_exchange_can_recover_a_delivery() {
        let message = json!({"role":"assistant","taskId":"task","turnId":"turn_1",
            "deliveryId":"d1","ts":42,"content":"done"});
        let ok = js::from_serde(&message);
        assert_eq!(
            completed_delivery(std::slice::from_ref(&ok)),
            Some(json!({
                "taskId":"task","turnId":"turn_1","deliveryId":"d1","endedAt":42.0
            }))
        );
        for flag in ["error", "partial", "_interim", "inherited"] {
            let mut invalid = message.clone();
            invalid[flag] = json!(true);
            assert!(completed_delivery(&[ok.clone(), js::from_serde(&invalid)]).is_none());
        }
        assert!(completed_delivery(&[ok, js::from_serde(&json!({"role":"user"}))]).is_none());
    }

    #[test]
    fn unattended_recovery_detection_matches_payload_client_msg_id_on_sr_receipts() {
        assert!(is_unattended_recovery_receipt(
            "sr_8f245896e6d84bf00f5914ccbdd814afc1c045b7",
            &json!({"clientMsgId": "unattended-recovery:1797777567404:1797778142815"})
        ));
        assert!(is_unattended_recovery_receipt(
            "sr_1be1e8104084e263acdd4448d9ad07fb5ee252ea",
            &json!({"clientMsgId": "unattended-recovery:77b2104b-c69e-4c4b-9e6a-1f90f563d7f2"})
        ));
        assert!(!is_unattended_recovery_receipt(
            "sr_1be1e8104084e263acdd4448d9ad07fb5ee252ea",
            &json!({"clientMsgId": "unattended:77b2104b-c69e-4c4b-9e6a-1f90f563d7f2"})
        ));
    }
}

use super::{creation, shared, text, truth, workspace, App, Failure, Inputs, Result};
use crate::{
    app::directory_list::{self, WorktreeMigration},
    ws_chat_native::lifecycle,
};
use multicc_core::{
    docs_memory_routes::WORKTREE_SUBDIR,
    js::string::js_trim,
    task_domain::{board, host::Facts},
    task_store::TaskStore,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

const MOVES: &str = "task:relocation";
const SESSION_FENCE: &str = "task-employee:session-fence";

fn refusal(code: &str) -> Failure {
    Failure::new(409, code, "任务或工作区归属已变更")
}

pub(crate) async fn relocate_task(
    app: &Arc<App>,
    request: Value,
) -> std::result::Result<Value, String> {
    let app = app.clone();
    let result = tokio::spawn(async move { relocate(&app, request).await })
        .await
        .map_err(|error| error.to_string())?;
    match result {
        Ok(value) => Ok(value),
        Err(error) if error.status < 500 => {
            let mut body = json!({"ok": false, "error": error.code});
            if matches!(
                error.code.as_str(),
                "workspace_directory_not_found"
                    | "workspace_directory_path_missing"
                    | "workspace_directory_permission_denied"
                    | "workspace_directory_home_or_above"
                    | "workspace_git_repo_missing"
                    | "workspace_base_branch_missing"
                    | "workspace_branch_missing"
                    | "workspace_worktree_missing"
                    | "workspace_readiness_failed"
                    | "workspace_worktree_invalid"
                    | "wake_sync_recovery_required"
            ) {
                body["message"] = json!(error.message);
            }
            Ok(json!({"reply": {"status": error.status, "body": body}}))
        }
        Err(error) => Err(error.code),
    }
}

async fn relocate(app: &Arc<App>, request: Value) -> Result<Value> {
    let target_id = js_trim(text(&request["body"]["dirId"])).to_owned();
    // Cross-directory relocation never carries uncommitted changes across repos;
    // users must commit or discard local changes before migrating.
    let carry = false;
    let owner = app.clone();
    let initial =
        tokio::task::spawn_blocking(move || {
            let (records, _) = shared::records(&owner)?;
            let board = shared::read_board(&owner.data_root)?;
            let card = board::resolve(&board, text(&request["taskId"]));
            if card.is_null() {
                return Err(Failure::new(404, "task_not_found", "任务不存在"));
            }
            let mut store = shared::store(&owner.data_root)?;
            let id = text(&card["id"]);
            let task = creation::get(&mut store, "task", id)?;
            let move_state = creation::get(&mut store, MOVES, id)?;
            let session = if move_state.is_null() {
                task["sessionId"]
                    .as_str()
                    .filter(|id| !id.is_empty())
                    .unwrap_or(text(&card["chatSessionId"]))
            } else {
                text(&move_state["source"]["id"])
            };
            let record = records
                .iter()
                .find(|record| record["id"] == session)
                .ok_or_else(|| refusal("task_workspace_session_mismatch"))?;
            if record["taskBoundTaskId"] != id
                || truth(&record["workspaceOwnerSessionId"])
                || records.iter().any(|other| {
                    other["id"] != session
                        && (other["workspaceOwnerSessionId"] == session
                            || (truth(&record["worktreePath"])
                                && directory_list::same_worktree_path(
                                    &other["worktreePath"],
                                    &record["worktreePath"],
                                )))
                })
            {
                return Err(refusal("task_shell_shared"));
            }
            if !task.is_null() {
                let shell_id = text(&task["ownerShellId"]);
                let shell = creation::get(&mut store, "shell", shell_id)?;
                let links = shared::store_call(&mut store, json!({"op":"list","kind":"link"}))?;
                if task["embedded"] == true
                    || (!shell_id.is_empty()
                        && (shell["sourceSessionId"] != session
                            || (shell["standalone"] != true
                                && links.as_array().into_iter().flatten().any(|link| {
                                    link["shellId"] == shell_id && link["taskId"] != id
                                }))))
                {
                    return Err(refusal("task_shell_shared"));
                }
            }
            let source = if move_state.is_null() {
                json!({"id":session,"dirId":record["dirId"],"branch":record["branch"],
                "worktreePath":record["worktreePath"],"workspaceState":record["workspaceState"]})
            } else {
                move_state["source"].clone()
            };
            Ok::<_, Failure>((id.to_owned(), source, move_state))
        })
        .await
        .map_err(|error| error.to_string())??;
    let (task_id, source, mut journal) = initial;
    let session = text(&source["id"]);
    lifecycle::check_id(session)?;
    let path_not_assigned =
        text(&source["worktreePath"]).is_empty() && text(&source["branch"]).is_empty();
    if path_not_assigned && !matches!(text(&source["workspaceState"]), "" | "planned") {
        return Err(refusal("invalid_worktree_path"));
    }
    let planned = source["workspaceState"] == "planned" || path_not_assigned;
    if !journal.is_null() && (journal["targetDirId"] != target_id || journal["carry"] != carry) {
        return Err(refusal("task_relocation_pending"));
    }
    let old = directory_list::ensure_workspace_directory(app, text(&source["dirId"])).await?;
    let target = directory_list::ensure_workspace_directory(app, &target_id).await?;
    let destination = target.path.join(WORKTREE_SUBDIR).join(session);
    let branch = format!("multicc/{session}");
    if old.path == target.path {
        return Err(refusal("task_relocation_same_checkout"));
    }
    let (old_path, old_branch) = if path_not_assigned {
        (
            old.path.join(WORKTREE_SUBDIR).join(session),
            branch.as_str(),
        )
    } else {
        (
            PathBuf::from(text(&source["worktreePath"])),
            text(&source["branch"]),
        )
    };
    let old_checkout = old_branch
        .strip_prefix("multicc/")
        .filter(|id| !id.is_empty())
        .ok_or_else(|| refusal("invalid_worktree_branch"))?;
    let parent = old_path
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| refusal("invalid_worktree_path"))?;
    if !old_path.is_absolute()
        || tokio::fs::canonicalize(parent).await.ok().as_ref() != Some(&old.path)
        || old_path.parent().and_then(Path::file_name)
            != Some(std::ffi::OsStr::new(WORKTREE_SUBDIR))
        || old_path.file_name() != Some(std::ffi::OsStr::new(old_checkout))
    {
        return Err(refusal("invalid_worktree_path"));
    }
    let (pause, _) = lifecycle::pause_and_wait(app, session, lifecycle::PausePolicy::Idle)
        .await
        .map_err(super::workspace::pause_failure)?;

    if journal.is_null() {
        workspace::idle(app, session).await?;
        if planned {
            match tokio::fs::symlink_metadata(&destination).await {
                Ok(_) => return Err(refusal("task_relocation_destination_claimed")),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
                Err(error) => return Err(error.to_string().into()),
            }
        }
        if !planned && source["workspaceState"] != "hibernated" {
            let status = crate::app::directory_list::git(
                &old_path,
                &["status", "--porcelain", "--ignore-submodules=none"],
            )
            .await
            .ok_or_else(|| refusal("task_relocation_source_unverifiable"))?;
            if !status.is_empty() {
                return Err(refusal("WORKTREE_MIGRATION_SOURCE_DIRTY"));
            }
        }
        let root = app.data_root.clone();
        let id = task_id.clone();
        let source = source.clone();
        let mut reservation = source.clone();
        reservation["worktreePath"] = json!(old_path);
        reservation["branch"] = json!(old_branch);
        if planned {
            reservation["workspaceState"] = json!("planned");
        }
        let path = destination.clone();
        let target_dir = target_id.clone();
        let target_branch = branch.clone();
        let target_base = target.base_branch.clone();
        let source_base = old.base_branch.clone();
        journal = tokio::task::spawn_blocking(move || {
            let mut store = shared::store(&root)?;
            creation::transaction(&mut store, |store| {
                let source_lease = workspace::reserve(store, &reservation, &source_base, "relocating")?;
                let target_path = path.to_str().ok_or_else(|| refusal("invalid_worktree_path"))?;
                let digest = format!("{:x}", Sha256::digest(target_path.as_bytes()));
                let workspace = format!("ws_{}", &digest[..32]);
                let prior = creation::get(store, "workspace:record", &workspace)?;
                if !prior.is_null() { return Err(refusal("task_relocation_destination_claimed")); }
                creation::set(store, "workspace:record", &workspace, &json!({"id":workspace,"path":path,
                    "ownerId":source["id"],"dirId":target_dir,"branch":target_branch,"baseRef":target_base,
                    "residency":"planned","version":1,"createdAt":shared::now(),"pins":[]}))?;
                let target_lease = if planned { Value::Null } else {
                    let epoch = multicc_core::random_id::random_uuid_v4().map_err(|error| error.to_string())?;
                    store.workspace_acquire(&json!({"workspaceId":workspace,"sessionId":source["id"],
                        "requestId":format!("task-relocation:{id}:{}", source_lease["id"]),"epoch":epoch,"now":shared::now(),
                        "executionLimit":workspace::env_number("MULTICC_WORKSPACE_RUN_LIMIT",64)?,
                        "residentLimit":workspace::env_number("MULTICC_WORKSPACE_RESIDENT_LIMIT",128)?,
                        "restoreLimit":workspace::env_number("MULTICC_WORKSPACE_RESTORE_LIMIT",2)?})).map_err(|code| refusal(&code))?
                };
                let journal = json!({"taskId":id,"source":source,"sourceLease":source_lease,"targetDirId":target_dir,
                    "targetPath":path,"targetBranch":target_branch,"targetWorkspaceId":workspace,"carry":carry,"targetLease":target_lease});
                creation::set(store, SESSION_FENCE, text(&source["id"]), &json!({"taskId":id,"sessionId":source["id"],
                    "taskRelocation":true,"token":source_lease["id"]}))?;
                creation::set(store, MOVES, &id, &journal)?;
                Ok::<_, Failure>(journal)
            })
        }).await.map_err(|error| error.to_string())??;
    }
    if journal["targetPath"] != json!(destination) || journal["targetBranch"] != branch {
        return Err(refusal("task_relocation_destination_changed"));
    }
    let root = app.data_root.clone();
    let claim = journal.clone();
    tokio::task::spawn_blocking(move || verify_reservations(&mut shared::store(&root)?, &claim))
        .await
        .map_err(|error| error.to_string())??;
    workspace::idle(app, session).await?;
    if journal["prepared"].is_null() {
        let details = if planned {
            json!({"planned":true})
        } else {
            if source["workspaceState"] == "hibernated" {
                directory_list::restore_worktree(&old.path, old_checkout, &old.base_branch)
                    .await
                    .map_err(|err| {
                        directory_list::WorkspaceError::from_worktree_error(
                            &old.name, &old.path, old_branch, &old_path, err,
                        )
                    })?;
            }
            let work = directory_list::prepare_worktree_migration(WorktreeMigration {
                source_repo: old.path.clone(),
                source_worktree: old_path,
                source_branch: old_branch.to_owned(),
                target_repo: target.path.clone(),
                target_session_id: session.to_owned(),
                target_base: Some(target.base_branch.clone()),
                carry_dirty: false,
            })
            .await
            .map_err(|code| refusal(&code))?;
            if work.path != destination || work.branch != branch {
                return Err(refusal("task_relocation_destination_changed"));
            }
            json!({"head":work.head,"sourceHead":work.source_head,"patchBytes":work.patch_bytes,
                "untrackedFiles":work.untracked_files,"ignoredPaths":work.ignored_paths})
        };
        journal["prepared"] = details;
        let root = app.data_root.clone();
        let saved = journal.clone();
        let id = task_id.clone();
        tokio::task::spawn_blocking(move || {
            creation::set(&mut shared::store(&root)?, MOVES, &id, &saved)
        })
        .await
        .map_err(|error| error.to_string())??;
    }
    if !planned {
        let head = directory_list::validate_worktree(&target.path, &destination, &branch)
            .await
            .map_err(|err| {
                directory_list::WorkspaceError::from_worktree_error(
                    &target.name,
                    &target.path,
                    &branch,
                    &destination,
                    err,
                )
            })?;
        if journal["prepared"]["head"] != head {
            return Err(refusal("task_relocation_destination_changed"));
        }
    }
    let move_state = journal.clone();
    lifecycle::change_paused(app, session, &pause, move |record, busy| {
        if busy {
            return Err("session is still active".into());
        }
        let source = &move_state["source"];
        let relocated = record["dirId"] == move_state["targetDirId"]
            && record["worktreePath"] == move_state["targetPath"];
        if record["taskBoundTaskId"] != move_state["taskId"]
            || truth(&record["workspaceOwnerSessionId"])
            || (!relocated
                && ["dirId", "worktreePath", "branch"]
                    .iter()
                    .any(|field| record[*field] != source[*field]))
        {
            return Err("task_relocation_session_changed".into());
        }
        if relocated {
            return if record["branch"] == move_state["targetBranch"]
                && record["workspaceId"] == move_state["targetWorkspaceId"]
            {
                Ok(())
            } else {
                Err("task_relocation_session_changed".into())
            };
        }
        if !planned {
            if record["retiredWorktrees"].is_null() {
                record["retiredWorktrees"] = json!([]);
            }
            let retired = record["retiredWorktrees"]
                .as_array_mut()
                .ok_or("invalid retired worktrees")?;
            if !retired.iter().any(|row| {
                directory_list::same_worktree_path(&row["worktreePath"], &source["worktreePath"])
            }) {
                retired.push(
                    json!({"dirId":source["dirId"],"worktreePath":source["worktreePath"],
                    "branch":source["branch"],"reason":"relocate","retiredAt":shared::now()}),
                );
            }
        }
        record["dirId"] = move_state["targetDirId"].clone();
        record["worktreePath"] = move_state["targetPath"].clone();
        record["branch"] = move_state["targetBranch"].clone();
        record["workspaceId"] = move_state["targetWorkspaceId"].clone();
        record["workspaceState"] = json!(if planned { "planned" } else { "awake" });
        record["workspaceBaseCommit"] = move_state["prepared"]["head"].clone();
        record["workspaceStateUpdatedAt"] = json!(shared::now());
        record["workspaceStateErrorCode"] = Value::Null;
        record["hibernatedAt"] = Value::Null;
        record["hibernateSnapshot"] = Value::Null;
        record["hibernateRemovedIgnored"] = Value::Null;
        record["cliSessionId"] = Value::Null;
        if let Some(fields) = record.as_object_mut() {
            fields.shift_remove("_streamSessionId");
        }
        Ok(())
    })
    .await?;
    let owner = app.clone();
    let response = tokio::task::spawn_blocking(move || complete(&owner, &journal, planned))
        .await
        .map_err(|error| error.to_string())??;
    lifecycle::publish(
        app,
        session,
        json!({"type":"session_updated","sessionId":session,"dirId":target_id,"cwd":destination}),
    );
    Ok(response)
}

fn complete(app: &App, journal: &Value, planned: bool) -> Result<Value> {
    let mut store = shared::store(&app.data_root)?;
    let inputs = Inputs::load(app, &mut store)?;
    let id = text(&journal["taskId"]);
    let session = &journal["source"]["id"];
    let record = inputs.record(session);
    if record["taskBoundTaskId"] != id
        || record["dirId"] != journal["targetDirId"]
        || record["worktreePath"] != journal["targetPath"]
        || record["workspaceId"] != journal["targetWorkspaceId"]
    {
        return Err(refusal("task_relocation_session_changed"));
    }
    let mut board = inputs.board;
    let card = &mut board["tasks"][id];
    if card["id"] != id
        || card["chatSessionId"] != *session
        || card["deleting"] == true
        || card["status"] == "archived"
        || (card["dirId"] != journal["source"]["dirId"]
            && card["dirId"] != journal["targetDirId"]
            && !card["dirId"].is_null())
    {
        return Err(refusal("task_relocation_board_changed"));
    }
    if card["dirId"] != journal["targetDirId"] || card["worktreePath"] != journal["targetPath"] {
        card["dirId"] = journal["targetDirId"].clone();
        card["worktreePath"] = journal["targetPath"].clone();
        card["branch"] = journal["targetBranch"].clone();
        card["moduleId"] = Value::Null;
        card["updatedAt"] = json!(shared::now());
        if let Some(refs) = card["refs"].as_array_mut() {
            for reference in refs
                .iter_mut()
                .filter(|reference| reference["sessionId"] == *session)
            {
                reference["dirId"] = journal["targetDirId"].clone();
            }
        }
        shared::persist(&app.data_root, &mut board)?;
    }
    creation::transaction(&mut store, |store| {
        if creation::get(store, MOVES, id)? != *journal {
            return Err(refusal("task_relocation_pending"));
        }
        verify_reservations(store, journal)?;
        let mut task = creation::get(store, "task", id)?;
        if !task.is_null() {
            if task["sessionId"] != *session {
                return Err(refusal("task_shell_shared"));
            }
            let shell_id = text(&task["ownerShellId"]).to_owned();
            let mut shell = creation::get(store, "shell", &shell_id)?;
            task["dirId"] = journal["targetDirId"].clone();
            if task.get("worktreePath").is_some() {
                task["worktreePath"] = journal["targetPath"].clone();
            }
            creation::set(store, "task", id, &task)?;
            if !shell.is_null() {
                if shell["sourceSessionId"] != *session {
                    return Err(refusal("task_shell_shared"));
                }
                shell["dirId"] = journal["targetDirId"].clone();
                creation::set(store, "shell", &shell_id, &shell)?;
            }
        }
        let old_id = text(&journal["sourceLease"]["workspaceId"]);
        let mut source = creation::get(store, "workspace:record", old_id)?;
        source["residency"] = json!(if planned { "planned" } else { "retained" });
        creation::set(store, "workspace:record", old_id, &source)?;
        let target_id = text(&journal["targetWorkspaceId"]);
        let mut target = creation::get(store, "workspace:record", target_id)?;
        target["residency"] = json!(if planned { "planned" } else { "resident" });
        target["head"] = journal["prepared"]["head"].clone();
        creation::set(store, "workspace:record", target_id, &target)?;
        creation::set(
            store,
            "workspace:binding",
            text(session),
            &json!({"sessionId":session,"workspaceId":target_id}),
        )?;
        for lease in [&journal["sourceLease"], &journal["targetLease"]]
            .into_iter()
            .filter(|lease| !lease.is_null())
        {
            store.workspace_transition(&json!({"workspaceId":lease["workspaceId"],"leaseId":lease["id"],"epoch":lease["epoch"],
                "state":"released","now":shared::now(),"fields":{"materializing":false}}))?;
        }
        if planned {
            shared::store_call(
                store,
                json!({"op":"remove","kind":"workspace:record","id":old_id}),
            )?;
        }
        shared::store_call(
            store,
            json!({"op":"remove","kind":SESSION_FENCE,"id":session}),
        )?;
        shared::store_call(store, json!({"op":"remove","kind":MOVES,"id":id}))?;
        Ok(())
    })?;
    let records = inputs.records.into_values().collect::<Vec<_>>();
    let task = shared::task_dto(
        &board,
        &board["tasks"][id],
        &records,
        Facts::default().host(),
    );
    Ok(
        json!({"ok":true,"task":task,"dirId":journal["targetDirId"],"cwd":journal["targetPath"],
        "carried":if journal["carry"] == true && !planned { journal["prepared"].clone() } else { Value::Null },"planned":planned}),
    )
}

fn verify_reservations(store: &mut TaskStore, journal: &Value) -> Result<()> {
    let session = text(&journal["source"]["id"]);
    let fence = creation::get(store, SESSION_FENCE, session)?;
    if fence["taskRelocation"] != true
        || fence["taskId"] != journal["taskId"]
        || fence["token"] != journal["sourceLease"]["id"]
    {
        return Err(refusal("task_relocation_pending"));
    }
    for expected in [&journal["sourceLease"], &journal["targetLease"]]
        .into_iter()
        .filter(|lease| !lease.is_null())
    {
        let workspace = text(&expected["workspaceId"]);
        let lease = creation::get(store, "workspace:lease", workspace)?;
        if lease["id"] != expected["id"]
            || lease["state"] != "reserved"
            || lease["sessionId"] != session
            || lease["epoch"] != expected["epoch"]
            || lease["generation"] != expected["generation"]
        {
            return Err(refusal("workspace_lease_stale"));
        }
        store
            .writer_lease_assert_empty(&json!({"workspaceId":workspace}))
            .map_err(|code| refusal(&code))?;
    }
    Ok(())
}

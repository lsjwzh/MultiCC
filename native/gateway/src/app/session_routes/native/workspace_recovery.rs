//! Session workspace recovery and relocation handlers for `session_routes::native`.

use std::path::{Path, PathBuf};

use multicc_core::{
    docs_memory_routes::WORKTREE_SUBDIR,
    js::{self, JsString},
    task_domain::text,
};
use serde_json::{json, Value};

use crate::app::{directory_list, App};
use crate::terminal::TerminalStatus;
use crate::ws_chat_native::lifecycle as owner;

use super::{
    backup_worktree, blocking, checkout, fail, refusal, remove_checkout, stop_terminal,
    terminal::{reset_terminal_thread, start_terminal_at, terminal_restart_spec},
    trimmed, worktree_disposal,
};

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

pub(super) struct RecoveryTarget {
    pub(super) directory: Value,
    pub(super) repo: PathBuf,
    pub(super) path: PathBuf,
    pub(super) branch: String,
    pub(super) shared_owner: Option<(String, Value)>,
}

pub(super) async fn recovery_target(
    app: &App,
    id: &str,
    record: &Value,
) -> Result<RecoveryTarget, String> {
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

pub(in crate::app::session_routes) async fn prepare_terminal_workspace(
    app: &App,
    id: &str,
) -> Result<(), String> {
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

pub(in crate::app::session_routes) async fn restore_session_workspace(
    app: &App,
    id: &str,
) -> Result<Value, String> {
    let expected = owner::read_record(app, id).await?;
    let dir_id = expected["dirId"].as_str().ok_or("directory not found")?;
    if !matches!(
        expected["workspaceState"].as_str(),
        None | Some("" | "awake" | "hibernated")
    ) {
        return Err("workspace_restore_unavailable".into());
    }
    // ensure_workspace_directory takes directory_write internally.
    let ready = directory_list::ensure_workspace_directory(app, dir_id)
        .await
        .map_err(|err| {
            eprintln!(
                "[multicc/session] workspace recovery {}: {}",
                err.code, err.detail
            );
            fail(err.status, &err.message)
        })?;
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
        let auto_sync = expected["autoSync"] != false;
        directory_list::restore_worktree_with_sync(
            &target.repo,
            id,
            &ready.base_branch,
            auto_sync,
        )
        .await?
    };
    let restored = json!({"worktreePath":restored,"branch":&target.branch});
    persist_workspace_recovery(app, id, expected, restored, target, &pause).await
}

#[allow(dead_code)]
// kept: not reachable from the Rust front door yet; wiring lands with the remaining no-node batches
pub(in crate::app::session_routes) async fn commit_workspace_recovery(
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

pub(super) async fn relocate(
    app: &App,
    id: &str,
    body: &Value,
    force: bool,
) -> Result<Value, String> {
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
        Some(terminal_restart_spec(&fresh, &app.data_root)?)
    } else {
        None
    };
    let session_id = id.to_owned();
    let source_dir = owner::read_directory(app, text(&current["dirId"])).await?;
    let table = app.session_records()?;
    let (record, cwd, carried_report) = {
        let old = current.clone();
        let dir = directory.clone();
        let (target_repo, expected, branch, old_tree) = blocking(move || {
            let rows =
                table.read(|tables| tables.sessions.values().cloned().collect::<Vec<_>>())?;
            let old_tree = worktree_disposal(&source_dir, &old, &rows, force)?;
            let (repo, path, branch, _) = checkout(&dir, &session_id)?;
            Ok((repo, path, branch, old_tree))
        })
        .await?;
        let cwd = directory_list::create_worktree(&target_repo, id, text(&directory["baseBranch"]))
            .await?;
        if cwd != expected {
            return Err("workspace_identity_conflict".into());
        }
        let carried_report = Value::Null;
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
            row["hibernatedAt"] = Value::Null;
            row["hibernateSnapshot"] = Value::Null;
            row["hibernateRemovedIgnored"] = Value::Null;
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
            let cleanup = blocking(move || {
                if force {
                    backup_worktree(&repo, &path, &branch)?;
                }
                remove_checkout(&repo, &path, &branch, force)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_workspace_record_compares_identity_and_worktree_fields_only() {
        let a = json!({
            "id": "s1",
            "createdAt": "2026-12-01T00:00:00Z",
            "kind": "chat",
            "dirId": "d1",
            "workspaceState": "active",
            "workspaceId": "ws1",
            "worktreePath": "/tmp/wt1",
            "branch": "multicc/s1",
            "workspaceOwnerSessionId": null,
            "workspaceBaseCommit": "abc",
            "taskExecutionSlot": false,
            "label": "Label A",
        });
        let mut b = a.clone();
        b["label"] = json!("Label B");
        assert!(same_workspace_record(&a, &b));

        let mut c = a.clone();
        c["workspaceState"] = json!("hibernated");
        assert!(!same_workspace_record(&a, &c));
    }
}

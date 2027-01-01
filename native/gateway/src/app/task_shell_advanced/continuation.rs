//! Independent task continuation workflow handlers (`independent-*`).

use std::cmp::Reverse;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use multicc_core::docs_memory_routes::WORKTREE_SUBDIR;
use multicc_core::js::{self, JsString, JsValue as V};
use multicc_core::orchestration_store;
use multicc_core::session_records::iso_timestamp_now;
use multicc_core::task_store::TaskStore;
use serde_json::{json, Map, Value};

use crate::app::{now_ms, App};
use crate::ws_chat_native::{first_tasks, lifecycle as owner};

use super::{
    blocking, git_cmd, id_hash, is_board_archived, is_board_deleted, open_task_store, read_board,
    read_transcript_values, rule_err, sort_key_i64, store_get, store_list, store_set, valid_id,
    with_tx,
};

const CONTINUATION_TERMINAL: &[&str] = &["applied", "cancelled", "failed"];

fn is_continuation_terminal(state: &str) -> bool {
    CONTINUATION_TERMINAL.contains(&state)
}

fn public_continuation(op: &Value) -> Value {
    if !op.is_object() {
        return Value::Null;
    }
    let state = op["state"].as_str().unwrap_or("");
    let mut out = Map::new();
    for key in [
        "id",
        "taskId",
        "shellId",
        "state",
        "sourceSessionId",
        "createdAt",
        "updatedAt",
    ] {
        out.insert(key.to_owned(), op.get(key).cloned().unwrap_or(Value::Null));
    }
    for key in [
        "phase",
        "reason",
        "targetSessionId",
        "detail",
        "manifest",
        "cleanup",
        "error",
        "appliedAt",
        "cancelledAt",
    ] {
        out.insert(key.to_owned(), op.get(key).cloned().unwrap_or(Value::Null));
    }
    out.insert("epoch".to_owned(), json!(op["epoch"].as_i64().unwrap_or(1)));
    let events = op["events"]
        .as_array()
        .map(|arr| {
            let start = arr.len().saturating_sub(20);
            Value::Array(arr[start..].to_vec())
        })
        .unwrap_or_else(|| json!([]));
    out.insert("events".to_owned(), events);
    out.insert(
        "capabilities".to_owned(),
        json!({
            "cancel": !is_continuation_terminal(state),
            "apply": state == "ready",
            "retry": state == "needs_attention",
        }),
    );
    Value::Object(out)
}

fn save_continuation(
    tasks: &mut TaskStore,
    mut op: Value,
    note: Option<Value>,
) -> Result<Value, String> {
    let now = now_ms();
    if let Some(mut event) = note {
        let mut events = op["events"].as_array().cloned().unwrap_or_default();
        if let Some(map) = event.as_object_mut() {
            map.insert("at".into(), json!(now));
        }
        events.push(event);
        if events.len() > 20 {
            let drain = events.len() - 20;
            events.drain(..drain);
        }
        op["events"] = Value::Array(events);
    }
    op["updatedAt"] = json!(now);
    let id = op["id"].as_str().unwrap_or("").to_owned();
    store_set(tasks, "independent", &id, &op)?;
    Ok(op)
}

fn task_is_independent(tasks: &TaskStore, task: &Value) -> bool {
    let Some(sid) = task["sessionId"].as_str().filter(|s| !s.is_empty()) else {
        return false;
    };
    let Some(owner_shell_id) = task["ownerShellId"].as_str().filter(|s| !s.is_empty()) else {
        return false;
    };
    let Ok(shell) = store_get(tasks, "shell", owner_shell_id) else {
        return false;
    };
    shell.is_object() && shell["sourceSessionId"].as_str() != Some(sid)
}

fn lookup_continuation(tasks: &TaskStore, id: &str) -> Result<Value, String> {
    let op = store_get(tasks, "independent", id)?;
    if !op.is_object() {
        return Err(rule_err(
            "continuation_not_found",
            404,
            "Continuation request not found",
            None,
            None,
        ));
    }
    Ok(op)
}

async fn check_session_busy_reason(app: &App, session_id: &str) -> Option<&'static str> {
    if session_id.is_empty() {
        return None;
    }
    let state = owner::task_state(app, session_id).await.ok();
    if state
        .as_ref()
        .and_then(|s| s.get("pendingUserInput"))
        .is_some_and(|p| p.is_object() && p["resolved"] != true)
    {
        return Some("awaiting_answer");
    }
    let live = owner::live(app, session_id).await;
    if live["streaming"] == true || live["working"] == true {
        return Some("turn_busy");
    }
    let root = app.data_root.clone();
    let sid = session_id.to_owned();
    let queued = blocking(move || {
        let frame =
            orchestration_store::chat_queue_snapshot(&root.join("orchestration.sqlite"), &sid)?;
        let has_items = matches!(frame.get("items"), Some(V::Array(items)) if !items.is_empty());
        let has_active = frame
            .get("active")
            .is_some_and(|v| !matches!(v, V::Null | V::Undefined));
        Ok(has_items || has_active)
    })
    .await
    .unwrap_or(false);
    if queued {
        return Some("queued_work");
    }
    None
}

async fn advance_continuation(app: &Arc<App>, op_id: &str) -> Result<Value, String> {
    let root = app.data_root.clone();
    let id_read = op_id.to_owned();
    let (current, task) = blocking(move || {
        let tasks = open_task_store(&root)?;
        let current = store_get(&tasks, "independent", &id_read)?;
        if !current.is_object() {
            return Ok((Value::Null, Value::Null));
        }
        let task_id = current["taskId"].as_str().unwrap_or("");
        let task = store_get(&tasks, "task", task_id)?;
        Ok((current, task))
    })
    .await?;

    if !current.is_object() || is_continuation_terminal(current["state"].as_str().unwrap_or("")) {
        return Ok(current);
    }

    if !task.is_object() {
        let root = app.data_root.clone();
        return blocking(move || {
            let mut tasks = open_task_store(&root)?;
            let age = now_ms().saturating_sub(sort_key_i64(&current, "createdAt"));
            let mut next = current.clone();
            if age < 60_000 {
                next["state"] = json!("waiting");
                next["reason"] = json!("task_pending");
                save_continuation(&mut tasks, next, None)
            } else {
                next["state"] = json!("needs_attention");
                next["phase"] = json!("task_missing");
                next["reason"] = json!("task_unknown");
                next["error"] = json!({ "code": "task_not_found" });
                save_continuation(&mut tasks, next, Some(json!({ "type": "task_missing" })))
            }
        })
        .await;
    }

    // Check live execution state before entering blocking workspace probe.
    let source_sid = task["sessionId"].as_str().unwrap_or("").to_owned();
    let busy_reason = check_session_busy_reason(app, &source_sid).await;

    let root = app.data_root.clone();
    let source_rec = owner::read_record(app, &source_sid)
        .await
        .unwrap_or(Value::Null);

    owner::write_records(app, move |session_records| {
        let mut tasks = open_task_store(&root)?;
        let current = store_get(&tasks, "independent", current["id"].as_str().unwrap_or(""))?;
        if !current.is_object() || is_continuation_terminal(current["state"].as_str().unwrap_or(""))
        {
            return Ok(current);
        }
        let task_id = current["taskId"].as_str().unwrap_or("").to_owned();
        let task = store_get(&tasks, "task", &task_id)?;
        if !task.is_object() {
            return Ok(current);
        }
        if task_is_independent(&tasks, &task) {
            let mut next = current;
            next["state"] = json!("failed");
            next["phase"] = json!("already_independent");
            next["reason"] = json!("already_independent");
            next["error"] = json!({ "code": "already_independent" });
            return save_continuation(
                &mut tasks,
                next,
                Some(json!({ "type": "already_independent" })),
            );
        }

        let board = read_board(&root);
        if is_board_deleted(&board, &task_id) {
            let mut next = current;
            next["state"] = json!("needs_attention");
            next["phase"] = json!("blocked");
            next["reason"] = json!("task_deleted");
            next["error"] = json!({ "code": "task_deleted" });
            return save_continuation(&mut tasks, next, None);
        }
        if is_board_archived(&board, &task_id) {
            let mut next = current;
            next["state"] = json!("needs_attention");
            next["phase"] = json!("blocked");
            next["reason"] = json!("task_archived");
            next["error"] = json!({ "code": "task_archived" });
            return save_continuation(&mut tasks, next, None);
        }
        if let Some(reason) = busy_reason {
            let mut next = current;
            next["state"] = json!("waiting");
            next["phase"] = json!("waiting");
            next["reason"] = json!(reason);
            next["detail"] = Value::Null;
            next["error"] = Value::Null;
            return save_continuation(&mut tasks, next, None);
        }

        // Probe directory & git workspace baseline.
        let dir_id = task["dirId"].as_str().unwrap_or("").to_owned();
        let directory = if dir_id.is_empty() {
            None
        } else {
            session_records
                .directory(&JsString::from(dir_id.as_str()))?
                .map(|d| js::to_serde(&d))
        };
        let Some(directory) = directory else {
            let mut next = current;
            next["state"] = json!("needs_attention");
            next["phase"] = json!("blocked");
            next["reason"] = json!("directory_missing");
            next["error"] = json!({ "code": "directory_missing" });
            return save_continuation(&mut tasks, next, None);
        };
        let dir_path = directory["path"].as_str().unwrap_or("");
        let base_branch = directory["baseBranch"].as_str().unwrap_or("").to_owned();
        let wt_path = source_rec["worktreePath"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .filter(|p| p.is_dir());

        let mut code_commit: Option<String> = None;
        let mut source_workspace: Option<String> = None;
        if let Some(wt) = wt_path.as_ref() {
            source_workspace = Some(wt.to_string_lossy().into_owned());
            if let Ok(status) = git_cmd(wt, &["status", "--porcelain"]) {
                if !status.is_empty() {
                    let mut next = current;
                    next["state"] = json!("waiting");
                    next["phase"] = json!("waiting");
                    next["reason"] = json!("uncommitted_changes");
                    next["detail"] = Value::Null;
                    next["error"] = Value::Null;
                    return save_continuation(&mut tasks, next, None);
                }
            }
            if !base_branch.is_empty() {
                if let Ok(ahead_raw) = git_cmd(
                    wt,
                    &[
                        "rev-list",
                        "--count",
                        &format!("refs/heads/{base_branch}..HEAD"),
                    ],
                ) {
                    let ahead: i64 = ahead_raw.trim().parse().unwrap_or(0);
                    if ahead > 0 {
                        let mut next = current;
                        next["state"] = json!("waiting");
                        next["phase"] = json!("waiting");
                        next["reason"] = json!("undelivered_changes");
                        next["detail"] = json!({ "ahead": ahead });
                        next["error"] = Value::Null;
                        return save_continuation(&mut tasks, next, None);
                    }
                }
            }
            code_commit = git_cmd(wt, &["rev-parse", "--verify", "HEAD"]).ok();
        } else if !dir_path.is_empty() && Path::new(dir_path).is_dir() && !base_branch.is_empty() {
            code_commit = git_cmd(
                Path::new(dir_path),
                &[
                    "rev-parse",
                    "--verify",
                    &format!("refs/heads/{base_branch}"),
                ],
            )
            .ok();
        }

        // Transition to preparing and allocate target execution session.
        let mut preparing = current;
        preparing["state"] = json!("preparing");
        preparing["phase"] = json!("preparing");
        preparing["reason"] = Value::Null;
        preparing["error"] = Value::Null;
        let preparing =
            save_continuation(&mut tasks, preparing, Some(json!({ "type": "preparing" })))?;

        let epoch = preparing["epoch"].as_i64().unwrap_or(1);
        let short_tid = task_id.strip_prefix("tsk_").unwrap_or(&task_id);
        let short_prefix: String = short_tid.chars().take(20).collect();
        let target_session_id = preparing["targetSessionId"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("task-{short_prefix}-x{epoch}"));

        let owned_msgs: Vec<Value> = read_transcript_values(&root, &source_sid)
            .into_iter()
            .filter(|m| m["taskId"].as_str() == Some(task_id.as_str()))
            .collect();
        let tail_start = owned_msgs.len().saturating_sub(10);
        let imported_messages: Vec<String> = owned_msgs[tail_start..]
            .iter()
            .filter_map(|m| m["id"].as_str().map(|mid| format!("{source_sid}:{mid}")))
            .collect();

        let manifest = json!({
            "codeCommit": code_commit,
            "baseBranch": if base_branch.is_empty() { Value::Null } else { json!(base_branch) },
            "sourceSessionId": source_sid,
            "sourceWorkspace": source_workspace,
            "attributionRevision": task.get("cursorVersion").cloned().unwrap_or(Value::Null),
            "roleSnapshotId": Value::Null,
            "snapshotId": Value::Null,
            "importedMessages": imported_messages,
        });

        let mut with_manifest = preparing;
        with_manifest["targetSessionId"] = json!(target_session_id);
        with_manifest["manifest"] = manifest;
        let with_manifest = save_continuation(
            &mut tasks,
            with_manifest,
            Some(json!({ "type": "manifest", "commit": code_commit })),
        )?;

        // Create target session record in SessionRecords if absent.
        let target_key = JsString::from(target_session_id.as_str());
        let created_target = owner::transact_session(
            session_records,
            "task-shell.independent-prepare",
            &target_session_id,
            |tables| {
                if tables.sessions.get(&target_key).is_some() {
                    return Ok(false);
                }
                let created_iso = iso_timestamp_now();
                let cli = task["runtime"]["cli"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .or_else(|| source_rec["cli"].as_str().filter(|s| !s.is_empty()))
                    .unwrap_or("claude");
                let wt = Path::new(dir_path)
                    .join(WORKTREE_SUBDIR)
                    .join(&target_session_id);
                let branch = format!("multicc/{target_session_id}");
                let mut rec = json!({
                    "id": target_session_id,
                    "dirId": dir_id,
                    "kind": "chat",
                    "cli": cli,
                    "label": task["title"].as_str().filter(|s| !s.is_empty()).unwrap_or("新任务"),
                    "taskBoundTaskId": task_id,
                    "autoContinue": true,
                    "autoCommit": true,
                    "autoSync": true,
                    "workspaceState": "planned",
                    "workspaceBaseCommit": code_commit,
                    "worktreePath": wt.to_string_lossy(),
                    "branch": branch,
                    "createdAt": created_iso,
                    "lastWorkAt": created_iso,
                });
                for key in [
                    "model",
                    "effort",
                    "provider",
                    "providerSelection",
                    "agent",
                    "rolePrompt",
                    "claudeWorkflow",
                    "preferSubtasks",
                    "subagent",
                    "cliAccounts",
                ] {
                    let val = task
                        .get("runtime")
                        .and_then(|r| r.get(key))
                        .filter(|v| !v.is_null())
                        .or_else(|| source_rec.get(key).filter(|v| !v.is_null()));
                    if let Some(val) = val {
                        rec[key] = val.clone();
                    }
                }
                tables.sessions.insert(js::from_serde(&rec))?;
                Ok(true)
            },
        )?;

        let mut ready = with_manifest;
        if created_target {
            ready["created"] = json!(true);
            ready = save_continuation(
                &mut tasks,
                ready,
                Some(json!({
                    "type": "execution_created",
                    "targetSessionId": target_session_id,
                })),
            )?;
        }
        ready["state"] = json!("ready");
        ready["phase"] = json!("ready");
        ready["reason"] = Value::Null;
        ready["error"] = Value::Null;
        save_continuation(&mut tasks, ready, Some(json!({ "type": "ready" })))
    })
    .await
}

pub(super) async fn independent_request(app: &Arc<App>, payload: &Value) -> Result<Value, String> {
    let client_msg_id = valid_id(&payload["clientMsgId"])
        .ok_or_else(|| rule_err("invalid_input", 400, "invalid clientMsgId", None, None))?;
    let shell_id = payload["shellId"].as_str().unwrap_or("").to_owned();
    let task_id = payload["taskId"].as_str().unwrap_or("").to_owned();
    let root = app.data_root.clone();

    enum RequestOutcome {
        Existing(Value),
        Created(String),
    }

    let outcome = blocking(move || {
        let mut tasks = open_task_store(&root)?;
        if store_get(&tasks, "shell", &shell_id)?.is_null() {
            return Err(rule_err(
                "task_shell_not_found",
                404,
                "Task shell not found",
                None,
                None,
            ));
        }
        if store_get(&tasks, "link", &format!("{shell_id}:{task_id}"))?.is_null() {
            return Err(rule_err(
                "task_not_linked",
                403,
                "This task is not part of the conversation",
                None,
                None,
            ));
        }
        let task = store_get(&tasks, "task", &task_id)?;
        if !task.is_object() {
            return Err(rule_err(
                "task_not_found",
                404,
                "Task not found",
                None,
                None,
            ));
        }
        let key = id_hash("ind_", &json!([task_id, client_msg_id]), 32);
        let existing = store_get(&tasks, "independent", &key)?;
        if existing.is_object() {
            return Ok(RequestOutcome::Existing(public_continuation(&existing)));
        }
        let all = store_list(&mut tasks, "independent")?;
        if let Some(open) = all.into_iter().find(|r| {
            r["taskId"].as_str() == Some(task_id.as_str())
                && !is_continuation_terminal(r["state"].as_str().unwrap_or(""))
        }) {
            return Ok(RequestOutcome::Existing(public_continuation(&open)));
        }
        if task_is_independent(&tasks, &task) {
            return Err(rule_err(
                "already_independent",
                409,
                "This task already has its own execution",
                None,
                None,
            ));
        }
        let board = read_board(&root);
        if is_board_deleted(&board, &task_id) {
            return Err(rule_err(
                "task_not_found",
                404,
                "Task not found",
                None,
                None,
            ));
        }

        let epoch = task["executionEpoch"].as_i64().unwrap_or(0) + 1;
        let op = json!({
            "id": key,
            "taskId": task_id,
            "shellId": shell_id,
            "sourceSessionId": task["sessionId"],
            "epoch": epoch,
            "state": "requested",
            "phase": "requested",
            "events": [],
            "clientMsgId": client_msg_id,
            "createdAt": now_ms(),
        });
        save_continuation(&mut tasks, op, Some(json!({ "type": "requested" })))?;
        Ok(RequestOutcome::Created(key))
    })
    .await?;

    match outcome {
        RequestOutcome::Existing(existing) => Ok(existing),
        RequestOutcome::Created(id) => {
            let advanced = advance_continuation(app, &id).await?;
            Ok(public_continuation(&advanced))
        }
    }
}

pub(super) async fn independent_list(app: &Arc<App>, payload: &Value) -> Result<Value, String> {
    let shell_id = payload["shellId"].as_str().unwrap_or("").to_owned();
    let root = app.data_root.clone();
    blocking(move || {
        let mut tasks = open_task_store(&root)?;
        let mut rows: Vec<Value> = store_list(&mut tasks, "independent")?
            .into_iter()
            .filter(|op| shell_id.is_empty() || op["shellId"].as_str() == Some(shell_id.as_str()))
            .collect();
        rows.sort_by_key(|r| Reverse(sort_key_i64(r, "createdAt")));
        let out: Vec<Value> = rows.iter().map(public_continuation).collect();
        Ok(Value::Array(out))
    })
    .await
}

pub(super) async fn independent_get(app: &Arc<App>, payload: &Value) -> Result<Value, String> {
    let continuation_id = payload["continuationId"].as_str().unwrap_or("").to_owned();
    let root = app.data_root.clone();
    blocking(move || {
        let tasks = open_task_store(&root)?;
        let op = lookup_continuation(&tasks, &continuation_id)?;
        Ok(public_continuation(&op))
    })
    .await
}

pub(super) async fn independent_apply(app: &Arc<App>, payload: &Value) -> Result<Value, String> {
    let continuation_id = payload["continuationId"].as_str().unwrap_or("").to_owned();
    let root = app.data_root.clone();
    let cid = continuation_id.clone();

    let (already, op, task) = blocking(move || {
        let tasks = open_task_store(&root)?;
        let op = lookup_continuation(&tasks, &cid)?;
        if op["state"].as_str() == Some("applied") {
            return Ok((Some(public_continuation(&op)), op, Value::Null));
        }
        if op["state"].as_str() != Some("ready") {
            return Err(rule_err(
                "continuation_not_ready",
                409,
                "This request is not ready to apply",
                None,
                None,
            ));
        }
        let task = store_get(&tasks, "task", op["taskId"].as_str().unwrap_or(""))?;
        if !task.is_object() {
            return Err(rule_err(
                "task_not_found",
                404,
                "Task not found",
                None,
                None,
            ));
        }
        if task["sessionId"] != op["sourceSessionId"] {
            return Err(rule_err(
                "continuation_source_changed",
                409,
                "This task already moved to another execution",
                None,
                None,
            ));
        }
        Ok((None, op, task))
    })
    .await?;

    if let Some(done) = already {
        return Ok(done);
    }

    let source_sid = task["sessionId"].as_str().unwrap_or("").to_owned();
    if check_session_busy_reason(app, &source_sid).await.is_some() {
        return Err(rule_err(
            "turn_busy",
            409,
            "Wait for the running work to finish before switching",
            None,
            None,
        ));
    }

    let target_sid = op["targetSessionId"].as_str().unwrap_or("").to_owned();
    let target_rec = owner::read_record(app, &target_sid).await?;
    if !target_rec.is_object() || target_rec["taskBoundTaskId"] != task["id"] {
        return Err(rule_err(
            "continuation_target_missing",
            409,
            "The prepared execution is gone",
            None,
            None,
        ));
    }

    let root = app.data_root.clone();
    let applied = blocking(move || {
        let mut tasks = open_task_store(&root)?;
        let now = now_ms();
        let (applied_op, updated_task) = with_tx(&mut tasks, |tx| {
            let fresh = store_get(tx, "task", op["taskId"].as_str().unwrap_or(""))?;
            if !fresh.is_object() || fresh["sessionId"] != op["sourceSessionId"] {
                return Err(rule_err(
                    "continuation_source_changed",
                    409,
                    "This task already moved to another execution",
                    None,
                    None,
                ));
            }
            let mut prev = fresh["previousExecutions"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            if prev.len() > 4 {
                let drain = prev.len() - 4;
                prev.drain(..drain);
            }
            prev.push(json!({
                "sessionId": op["sourceSessionId"],
                "at": now,
                "reason": "independent-continue",
            }));

            let mut next_task = fresh.clone();
            next_task["sessionId"] = op["targetSessionId"].clone();
            next_task["ready"] = json!(true);
            next_task["executionEpoch"] = op["epoch"].clone();
            next_task["independentAt"] = json!(now);
            next_task["previousExecutions"] = Value::Array(prev);
            next_task["independentFrom"] = json!({
                "sessionId": op["sourceSessionId"],
                "codeCommit": op["manifest"]["codeCommit"],
                "sourceWorkspace": op["manifest"]["sourceWorkspace"],
            });
            if fresh["chatSessionId"] == op["sourceSessionId"] {
                next_task["chatSessionId"] = op["targetSessionId"].clone();
            }
            let tid = fresh["id"].as_str().unwrap_or("").to_owned();
            store_set(tx, "task", &tid, &next_task)?;

            let sh_id = op["shellId"].as_str().unwrap_or("");
            if !sh_id.is_empty() {
                store_set(
                    tx,
                    "link",
                    &format!("{sh_id}:{tid}"),
                    &json!({ "shellId": sh_id, "taskId": tid }),
                )?;
            }

            let mut next_op = op.clone();
            next_op["state"] = json!("applied");
            next_op["phase"] = json!("applied");
            next_op["appliedAt"] = json!(now);
            next_op["reason"] = Value::Null;
            next_op["error"] = Value::Null;
            let saved_op = save_continuation(tx, next_op, Some(json!({ "type": "applied" })))?;
            Ok((saved_op, next_task))
        })?;

        let board_file = root.join("task_board.json");
        let mut board_doc = read_board(&root);
        let _ = first_tasks::index(&board_file, &mut board_doc, &updated_task);
        Ok(public_continuation(&applied_op))
    })
    .await?;

    Ok(applied)
}

pub(super) async fn independent_cancel(app: &Arc<App>, payload: &Value) -> Result<Value, String> {
    let continuation_id = payload["continuationId"].as_str().unwrap_or("").to_owned();
    let root = app.data_root.clone();
    let cid = continuation_id.clone();

    let (already, op) = blocking(move || {
        let tasks = open_task_store(&root)?;
        let op = lookup_continuation(&tasks, &cid)?;
        if op["state"].as_str() == Some("cancelled") {
            return Ok((Some(public_continuation(&op)), op));
        }
        if op["state"].as_str() == Some("applied") {
            return Err(rule_err(
                "continuation_applied",
                409,
                "An applied switch is not cancelled",
                None,
                None,
            ));
        }
        Ok((None, op))
    })
    .await?;

    if let Some(done) = already {
        return Ok(done);
    }

    let target_sid = op["targetSessionId"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let created = op["created"] == true;
    let target_busy = match target_sid.as_deref() {
        Some(sid) if created => check_session_busy_reason(app, sid).await.is_some(),
        _ => false,
    };

    let root = app.data_root.clone();
    owner::write_records(app, move |session_records| {
        let mut tasks = open_task_store(&root)?;
        let mut next_op = op.clone();
        let cleanup = match target_sid.as_deref() {
            Some(sid) if created => {
                let task_id = op["taskId"].as_str().unwrap_or("");
                let other_users: Vec<String> = store_list(&mut tasks, "task")?
                    .into_iter()
                    .filter(|t| {
                        t["id"].as_str() != Some(task_id) && t["sessionId"].as_str() == Some(sid)
                    })
                    .filter_map(|t| t["id"].as_str().map(str::to_owned))
                    .take(10)
                    .collect();
                let has_history = !read_transcript_values(&root, sid).is_empty();
                if !other_users.is_empty() {
                    next_op["detail"] = json!({ "tasks": other_users });
                }
                if target_busy || has_history || !other_users.is_empty() {
                    "kept".to_owned()
                } else {
                    let key = JsString::from(sid);
                    let removed = owner::transact_session(
                        session_records,
                        "task-shell.independent-cancel",
                        sid,
                        |tables| Ok(tables.sessions.remove(&key).is_some()),
                    )
                    .unwrap_or(false);
                    if removed {
                        "removed".to_owned()
                    } else {
                        "kept".to_owned()
                    }
                }
            }
            Some(_) => "kept".to_owned(),
            None => "none".to_owned(),
        };

        next_op["state"] = json!("cancelled");
        next_op["phase"] = json!("cancelled");
        next_op["cancelledAt"] = json!(now_ms());
        next_op["cleanup"] = json!(cleanup);
        next_op["reason"] = Value::Null;
        let saved = save_continuation(
            &mut tasks,
            next_op,
            Some(json!({ "type": "cancelled", "cleanup": cleanup })),
        )?;
        Ok(public_continuation(&saved))
    })
    .await
}

pub(super) async fn independent_retry(app: &Arc<App>, payload: &Value) -> Result<Value, String> {
    let continuation_id = payload["continuationId"].as_str().unwrap_or("").to_owned();
    let root = app.data_root.clone();
    let cid = continuation_id.clone();

    blocking(move || {
        let mut tasks = open_task_store(&root)?;
        let op = lookup_continuation(&tasks, &cid)?;
        if op["state"].as_str() != Some("needs_attention") {
            return Err(rule_err(
                "continuation_not_retryable",
                409,
                "Only a blocked request can be retried",
                None,
                None,
            ));
        }
        let mut next = op;
        next["state"] = json!("requested");
        next["phase"] = json!("requested");
        next["reason"] = Value::Null;
        next["error"] = Value::Null;
        next["detail"] = Value::Null;
        save_continuation(&mut tasks, next, Some(json!({ "type": "retry" })))?;
        Ok(())
    })
    .await?;

    let advanced = advance_continuation(app, &continuation_id).await?;
    Ok(public_continuation(&advanced))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn continuation_terminal_states_and_projection_match_contract() {
        assert!(is_continuation_terminal("applied"));
        assert!(is_continuation_terminal("cancelled"));
        assert!(is_continuation_terminal("failed"));
        assert!(!is_continuation_terminal("pending"));
        assert!(!is_continuation_terminal("running"));

        assert_eq!(public_continuation(&Value::Null), Value::Null);
        let projected = public_continuation(&json!({
            "id": "cont_1",
            "state": "applied",
            "internalSecret": true,
        }));
        assert_eq!(projected["id"], "cont_1");
        assert_eq!(projected["state"], "applied");
        assert!(projected.get("internalSecret").is_none());
    }
}

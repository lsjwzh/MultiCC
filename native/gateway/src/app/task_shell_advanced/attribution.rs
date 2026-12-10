//! Task attribution decision handlers (`attribution-list`, `accept`, `dismiss`, `defer`, `undo`).

use std::cmp::Reverse;
use std::sync::Arc;

use multicc_core::task_store::TaskStore;
use serde_json::{json, Map, Value};

use crate::app::{now_ms, App};
use crate::ws_chat_native::lifecycle as owner;

use super::operations::{find_operation_entry, task_operations_apply, task_operations_undo};
use super::{
    blocking, detect_busy_turns, open_task_store, rule_err, sort_key_i64, store_get, store_list,
    store_set, task_title, valid_id, with_tx,
};

fn is_decision_open(state: &str) -> bool {
    matches!(state, "pending" | "unclassified" | "deferred" | "queued")
}

fn public_decision(tasks: &TaskStore, row: &Value) -> Value {
    if !row.is_object() {
        return Value::Null;
    }
    let mut out = Map::new();
    for key in [
        "id",
        "shellId",
        "sessionId",
        "turnId",
        "receiptId",
        "fromTaskId",
        "toTaskId",
        "relation",
        "mode",
        "action",
        "path",
        "state",
        "reason",
        "createdAt",
    ] {
        out.insert(key.to_owned(), row.get(key).cloned().unwrap_or(Value::Null));
    }
    let from_title = row["fromTaskId"]
        .as_str()
        .and_then(|id| task_title(tasks, id));
    let to_title = row["toTaskId"]
        .as_str()
        .and_then(|id| task_title(tasks, id))
        .or_else(|| {
            row["taskName"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        });
    out.insert(
        "fromTaskTitle".to_owned(),
        from_title.map(Value::String).unwrap_or(Value::Null),
    );
    out.insert(
        "toTaskTitle".to_owned(),
        to_title.map(Value::String).unwrap_or(Value::Null),
    );
    out.insert("hidden".to_owned(), json!(row["hidden"] == true));
    for key in [
        "taskName",
        "directoryHint",
        "updatedAt",
        "resolvedAt",
        "deferredAt",
        "queuedAt",
        "apply",
        "lastError",
    ] {
        out.insert(key.to_owned(), row.get(key).cloned().unwrap_or(Value::Null));
    }
    out.insert(
        "revisions".to_owned(),
        json!(row["revisions"].as_i64().unwrap_or(0)),
    );
    out.insert(
        "queueAttempts".to_owned(),
        json!(row["queueAttempts"].as_i64().unwrap_or(0)),
    );
    Value::Object(out)
}

fn lookup_decision(tasks: &TaskStore, shell_id: &str, decision_id: &str) -> Result<Value, String> {
    let row = store_get(tasks, "attr-decision", decision_id)?;
    if !row.is_object() || row["shellId"].as_str() != Some(shell_id) {
        return Err(rule_err(
            "attribution_decision_not_found",
            404,
            "Suggestion not found",
            None,
            None,
        ));
    }
    Ok(row)
}

fn publish_attribution_notice(app: &App, row: &Value, kind: &str, include_hint: bool) {
    let Some(sid) = row["sessionId"].as_str().filter(|s| !s.is_empty()) else {
        return;
    };
    let mut notice = json!({
        "type": "task_attribution_updated",
        "decisionId": row["id"],
        "state": row["state"],
        "kind": kind,
    });
    if include_hint && row.get("directoryHint").is_some_and(Value::is_object) {
        notice["directoryHint"] = row["directoryHint"].clone();
    }
    if kind == "applied" {
        notice["toTaskId"] = row["toTaskId"].clone();
        notice["fromTaskId"] = row["fromTaskId"].clone();
    }
    owner::publish(app, sid, notice);
}

pub(super) async fn attribution_list(app: &Arc<App>, payload: &Value) -> Result<Value, String> {
    let shell_id = payload["shellId"].as_str().unwrap_or("").to_owned();
    let include_hidden = payload["includeHidden"] == true;
    let root = app.data_root.clone();
    blocking(move || {
        let mut tasks = open_task_store(&root)?;
        let mut rows: Vec<Value> = store_list(&mut tasks, "attr-decision")?
            .into_iter()
            .filter(|r| {
                r["shellId"].as_str() == Some(shell_id.as_str())
                    && (include_hidden || r["hidden"] != true)
            })
            .collect();
        rows.sort_by_key(|r| Reverse(sort_key_i64(r, "createdAt")));
        let out: Vec<Value> = rows.iter().map(|r| public_decision(&tasks, r)).collect();
        Ok(Value::Array(out))
    })
    .await
}

pub(super) async fn attribution_accept(app: &Arc<App>, payload: &Value) -> Result<Value, String> {
    let shell_id = payload["shellId"].as_str().unwrap_or("").to_owned();
    let decision_id = payload["decisionId"].as_str().unwrap_or("").to_owned();
    let client_msg_id = match payload.get("clientMsgId") {
        None | Some(Value::Null) => format!("accept_{decision_id}"),
        Some(value) => valid_id(value)
            .ok_or_else(|| rule_err("invalid_input", 400, "invalid clientMsgId", None, None))?,
    };

    let root = app.data_root.clone();
    let sh = shell_id.clone();
    let dec = decision_id.clone();
    let (already_done, row) = blocking(move || {
        let tasks = open_task_store(&root)?;
        let row = lookup_decision(&tasks, &sh, &dec)?;
        if row["state"].as_str() == Some("applied") {
            return Ok((Some(public_decision(&tasks, &row)), row));
        }
        let state = row["state"].as_str().unwrap_or("");
        if !is_decision_open(state) {
            return Err(rule_err(
                "attribution_decision_resolved",
                409,
                "This suggestion is already resolved",
                None,
                None,
            ));
        }
        let to_task_id = row["toTaskId"].as_str().unwrap_or("");
        if row["path"].as_str() == Some("none") || to_task_id.is_empty() {
            return Err(rule_err(
                "attribution_verdict_unavailable",
                409,
                "This verdict has no target; classify the turn again",
                None,
                None,
            ));
        }
        let shell = store_get(&tasks, "shell", &sh)?;
        let target = store_get(&tasks, "task", to_task_id)?;
        if let (Some(target_dir), Some(shell_dir)) = (
            target["dirId"].as_str().filter(|s| !s.is_empty()),
            shell["dirId"].as_str().filter(|s| !s.is_empty()),
        ) {
            if target_dir != shell_dir {
                return Err(rule_err(
                    "project_mismatch",
                    403,
                    "Target task belongs to a different project",
                    None,
                    None,
                ));
            }
        }
        Ok((None, row))
    })
    .await?;

    if let Some(done) = already_done {
        return Ok(done);
    }

    // Check if the referenced turn is currently busy; if so, mark decision queued.
    let turn_sid = row["sessionId"].as_str().unwrap_or("").to_owned();
    let turn_tid = row["turnId"].as_str().unwrap_or("").to_owned();
    if !turn_sid.is_empty() && !turn_tid.is_empty() {
        let busy = detect_busy_turns(app, &[(turn_sid.clone(), turn_tid.clone())]).await;
        if !busy.is_empty() {
            let root = app.data_root.clone();
            let row_q = row.clone();
            let client_q = client_msg_id.clone();
            let (updated_row, public_row) = blocking(move || {
                let mut tasks = open_task_store(&root)?;
                let now = now_ms();
                let mut next = row_q;
                next["state"] = json!("queued");
                if next.get("queuedAt").is_none_or(Value::is_null) {
                    next["queuedAt"] = json!(now);
                }
                next["updatedAt"] = json!(now);
                next["queueAttempts"] = json!(next["queueAttempts"].as_i64().unwrap_or(0));
                if next.get("queueClientMsgId").is_none_or(Value::is_null) {
                    next["queueClientMsgId"] = json!(client_q);
                }
                store_set(&mut tasks, "attr-decision", &decision_id, &next)?;
                let pub_row = public_decision(&tasks, &next);
                Ok((next, pub_row))
            })
            .await?;
            publish_attribution_notice(app, &updated_row, "queued", false);
            return Ok(public_row);
        }
    }

    let is_identity = row["path"].as_str() == Some("identity");
    if is_identity {
        let root = app.data_root.clone();
        let row_id_move = row.clone();
        let sh_id = shell_id.clone();
        let client_id = client_msg_id.clone();
        let (updated_row, public_row) = blocking(move || {
            let mut tasks = open_task_store(&root)?;
            let now = now_ms();
            let to_task_id = row_id_move["toTaskId"].as_str().unwrap_or("").to_owned();
            let receipt_id = row_id_move["receiptId"].as_str().unwrap_or("").to_owned();
            let session_id = row_id_move["sessionId"].as_str().unwrap_or("").to_owned();
            let shell = store_get(&tasks, "shell", &sh_id)?;
            if !shell.is_object() {
                return Err(rule_err(
                    "task_shell_not_found",
                    404,
                    "Task shell not found",
                    None,
                    None,
                ));
            }
            let next_row = with_tx(&mut tasks, |tx| {
                // Ensure target task exists; create lightweight task entry if absent.
                if store_get(tx, "task", &to_task_id)?.is_null() {
                    let title = row_id_move["taskName"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .unwrap_or("新任务");
                    store_set(
                        tx,
                        "task",
                        &to_task_id,
                        &json!({
                            "id": to_task_id,
                            "dirId": shell["dirId"],
                            "sessionId": session_id,
                            "ownerShellId": sh_id,
                            "title": title,
                            "status": "open",
                            "ready": true,
                            "createdAt": now,
                            "updatedAt": now,
                        }),
                    )?;
                }
                let link_key = format!("{sh_id}:{to_task_id}");
                if store_get(tx, "link", &link_key)?.is_null() {
                    store_set(
                        tx,
                        "link",
                        &link_key,
                        &json!({ "shellId": sh_id, "taskId": to_task_id }),
                    )?;
                }
                let mut next_shell = shell.clone();
                next_shell["currentTaskId"] = json!(to_task_id);
                next_shell["cursorVersion"] =
                    json!(next_shell["cursorVersion"].as_i64().unwrap_or(0) + 1);
                next_shell["updatedAt"] = json!(now);
                store_set(tx, "shell", &sh_id, &next_shell)?;
                if !receipt_id.is_empty() {
                    let mut rec = store_get(tx, "receipt", &receipt_id)?;
                    if rec.is_object() {
                        rec["taskId"] = json!(to_task_id);
                        store_set(tx, "receipt", &receipt_id, &rec)?;
                    }
                }
                let mut next = row_id_move.clone();
                next["state"] = json!("applied");
                next["resolvedAt"] = json!(now);
                next["apply"] = json!({
                    "kind": "identity",
                    "taskId": to_task_id,
                    "clientMsgId": client_id,
                });
                store_set(tx, "attr-decision", &decision_id, &next)?;
                Ok(next)
            })?;
            let pub_row = public_decision(&tasks, &next_row);
            Ok((next_row, pub_row))
        })
        .await?;
        publish_attribution_notice(app, &updated_row, "applied", true);
        return Ok(public_row);
    }

    // Overlay path: delegate to task_operations_apply for this single turn.
    let op_payload = json!({
        "op": "task-operations-apply",
        "shellId": shell_id,
        "clientMsgId": client_msg_id,
        "queue": false,
        "turns": [{
            "sessionId": row["sessionId"],
            "turnId": row["turnId"],
        }],
        "target": {
            "taskId": row["toTaskId"],
        },
    });
    match task_operations_apply(app, &op_payload).await {
        Ok(op_result) => {
            let root = app.data_root.clone();
            let row_done = row.clone();
            let client_done = client_msg_id.clone();
            let (updated_row, public_row) = blocking(move || {
                let mut tasks = open_task_store(&root)?;
                let now = now_ms();
                let mut next = row_done;
                let applied = op_result["status"].as_str() == Some("applied");
                next["state"] = json!(if applied { "applied" } else { "reverted" });
                next["resolvedAt"] = json!(now);
                next["apply"] = json!({
                    "kind": "overlay",
                    "operationId": op_result["id"],
                    "clientMsgId": client_done,
                });
                store_set(&mut tasks, "attr-decision", &decision_id, &next)?;
                let pub_row = public_decision(&tasks, &next);
                Ok((next, pub_row))
            })
            .await?;
            publish_attribution_notice(app, &updated_row, "applied", true);
            Ok(public_row)
        }
        Err(error) => {
            let root = app.data_root.clone();
            let row_fail = row.clone();
            let msg: String = error.chars().take(200).collect();
            if let Ok(failed_row) = blocking(move || {
                let mut tasks = open_task_store(&root)?;
                let mut next = row_fail;
                next["state"] = json!("failed");
                next["lastError"] = json!(msg);
                store_set(&mut tasks, "attr-decision", &decision_id, &next)?;
                Ok(next)
            })
            .await
            {
                publish_attribution_notice(app, &failed_row, "failed", false);
            }
            Err(error)
        }
    }
}

pub(super) async fn attribution_resolve(
    app: &Arc<App>,
    payload: &Value,
    defer: bool,
) -> Result<Value, String> {
    let shell_id = payload["shellId"].as_str().unwrap_or("").to_owned();
    let decision_id = payload["decisionId"].as_str().unwrap_or("").to_owned();
    let target_state = if defer { "deferred" } else { "dismissed" };
    let root = app.data_root.clone();
    let (updated_row, public_row, changed) = blocking(move || {
        let mut tasks = open_task_store(&root)?;
        let row = lookup_decision(&tasks, &shell_id, &decision_id)?;
        let cur_state = row["state"].as_str().unwrap_or("");
        if cur_state == target_state {
            let pub_row = public_decision(&tasks, &row);
            return Ok((row, pub_row, false));
        }
        if !is_decision_open(cur_state) {
            return Err(rule_err(
                "attribution_decision_resolved",
                409,
                "This suggestion is already resolved",
                None,
                None,
            ));
        }
        let mut next = row.clone();
        next["state"] = json!(target_state);
        let now = now_ms();
        if defer {
            next["deferredAt"] = json!(now);
        } else {
            next["resolvedAt"] = json!(now);
        }
        store_set(&mut tasks, "attr-decision", &decision_id, &next)?;
        let pub_row = public_decision(&tasks, &next);
        Ok((next, pub_row, true))
    })
    .await?;
    if changed {
        publish_attribution_notice(app, &updated_row, target_state, false);
    }
    Ok(public_row)
}

pub(super) async fn attribution_undo(app: &Arc<App>, payload: &Value) -> Result<Value, String> {
    let shell_id = payload["shellId"].as_str().unwrap_or("").to_owned();
    let decision_id = payload["decisionId"].as_str().unwrap_or("").to_owned();
    let root = app.data_root.clone();
    let sh = shell_id.clone();
    let dec = decision_id.clone();
    let (already, row) = blocking(move || {
        let tasks = open_task_store(&root)?;
        let row = lookup_decision(&tasks, &sh, &dec)?;
        if row["state"].as_str() == Some("reverted") {
            return Ok((Some(public_decision(&tasks, &row)), row));
        }
        if row["state"].as_str() != Some("applied") || !row["apply"].is_object() {
            return Err(rule_err(
                "attribution_decision_not_applied",
                409,
                "Nothing to undo",
                None,
                None,
            ));
        }
        Ok((None, row))
    })
    .await?;

    if let Some(done) = already {
        return Ok(done);
    }

    if row["apply"]["kind"].as_str() == Some("overlay") {
        let op_id = row["apply"]["operationId"]
            .as_str()
            .unwrap_or("")
            .to_owned();
        let op_status = {
            let root = app.data_root.clone();
            let op_id_check = op_id.clone();
            blocking(move || {
                let mut tasks = open_task_store(&root)?;
                let (_, op_row) = find_operation_entry(&mut tasks, &op_id_check)?;
                Ok(op_row["status"].as_str().unwrap_or("").to_owned())
            })
            .await?
        };
        if op_status != "reverted" {
            task_operations_undo(
                app,
                &json!({
                    "op": "task-operations-undo",
                    "operationId": op_id,
                    "clientMsgId": format!("undo_{decision_id}"),
                }),
            )
            .await?;
        }
    } else {
        // Identity undo: restore shell cursor back to fromTaskId if it hasn't moved on.
        let root = app.data_root.clone();
        let sh = shell_id.clone();
        let from_tid = row["fromTaskId"].as_str().map(str::to_owned);
        let to_tid = row["toTaskId"].as_str().unwrap_or("").to_owned();
        blocking(move || {
            let mut tasks = open_task_store(&root)?;
            let shell = store_get(&tasks, "shell", &sh)?;
            if !shell.is_object() || shell["currentTaskId"].as_str() != Some(to_tid.as_str()) {
                return Err(rule_err(
                    "attribution_undo_conflict",
                    409,
                    "The conversation moved on; this change cannot be undone",
                    None,
                    None,
                ));
            }
            let mut next_shell = shell;
            next_shell["currentTaskId"] = from_tid.map(Value::String).unwrap_or(Value::Null);
            next_shell["cursorVersion"] =
                json!(next_shell["cursorVersion"].as_i64().unwrap_or(0) + 1);
            next_shell["updatedAt"] = json!(now_ms());
            store_set(&mut tasks, "shell", &sh, &next_shell)
        })
        .await?;
    }

    let root = app.data_root.clone();
    let row_rev = row.clone();
    let (updated_row, public_row) = blocking(move || {
        let mut tasks = open_task_store(&root)?;
        let mut next = row_rev;
        next["state"] = json!("reverted");
        next["resolvedAt"] = json!(now_ms());
        store_set(&mut tasks, "attr-decision", &decision_id, &next)?;
        let pub_row = public_decision(&tasks, &next);
        Ok((next, pub_row))
    })
    .await?;
    publish_attribution_notice(app, &updated_row, "reverted", false);
    Ok(public_row)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_decision_open_matches_expected_lifecycle_states() {
        for open in ["pending", "unclassified", "deferred", "queued"] {
            assert!(is_decision_open(open), "{open} should be open");
        }
        for closed in ["accepted", "dismissed", "reverted", "applied", ""] {
            assert!(!is_decision_open(closed), "{closed} should be closed");
        }
    }
}

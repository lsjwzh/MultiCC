//! Task operation preview, apply, cancel, and undo handlers (`task-operations-*`).

use std::sync::Arc;

use multicc_core::task_store::TaskStore;
use serde_json::{json, Map, Value};

use crate::app::{now_ms, App};
use crate::ws_chat_native::lifecycle as owner;

use super::{
    blocking, detect_busy_turns, id_hash, lookup_turn_effective_task, normalized_target_task,
    open_task_store, preview_token_for, resolve_shell_scope, resolve_turns_input, rule_err,
    sha256_hex, store_entries, store_get, store_list, store_remove, store_set, task_title,
    turns_to_json, valid_id, with_tx,
};

fn op_storage_key(shell_id: &str, client_msg_id: &str) -> String {
    id_hash("op_", &json!([shell_id, client_msg_id]), 40)
}

fn public_operation(record: &Value) -> Value {
    if !record.is_object() {
        return Value::Null;
    }
    let mut out = Map::new();
    for key in [
        "id",
        "kind",
        "shellId",
        "status",
        "clientMsgId",
        "targetTaskId",
    ] {
        out.insert(
            key.to_owned(),
            record.get(key).cloned().unwrap_or(Value::Null),
        );
    }
    for key in [
        "previous",
        "turns",
        "effects",
        "appliedAt",
        "queuedAt",
        "resolvedAt",
        "undoneAt",
        "lastError",
    ] {
        out.insert(
            key.to_owned(),
            record.get(key).cloned().unwrap_or(Value::Null),
        );
    }
    out.insert(
        "blocked".to_owned(),
        record
            .get("blocked")
            .filter(|v| v.is_array())
            .cloned()
            .unwrap_or_else(|| json!([])),
    );
    out.insert(
        "createdAt".to_owned(),
        record.get("createdAt").cloned().unwrap_or(Value::Null),
    );
    Value::Object(out)
}

pub(super) fn find_operation_entry(
    tasks: &mut TaskStore,
    operation_id: &str,
) -> Result<(String, Value), String> {
    if operation_id.is_empty() {
        return Err(rule_err(
            "operation_not_found",
            404,
            "Change not found",
            None,
            None,
        ));
    }
    let direct = store_get(tasks, "task-op", operation_id)?;
    if direct.is_object() && direct["id"].as_str() == Some(operation_id) {
        return Ok((operation_id.to_owned(), direct));
    }
    for (key, row) in store_entries(tasks, "task-op")? {
        if row["id"].as_str() == Some(operation_id) {
            return Ok((key, row));
        }
    }
    Err(rule_err(
        "operation_not_found",
        404,
        "Change not found",
        None,
        None,
    ))
}

pub(super) async fn task_operations_list(app: &Arc<App>, payload: &Value) -> Result<Value, String> {
    let shell_id = payload["shellId"].as_str().unwrap_or("").to_owned();
    let root = app.data_root.clone();
    blocking(move || {
        let mut tasks = open_task_store(&root)?;
        let rows = store_list(&mut tasks, "task-op")?;
        let filtered: Vec<Value> = rows
            .into_iter()
            .filter(|r| shell_id.is_empty() || r["shellId"].as_str() == Some(shell_id.as_str()))
            .map(|r| public_operation(&r))
            .collect();
        Ok(Value::Array(filtered))
    })
    .await
}

pub(super) async fn task_operations_preview(
    app: &Arc<App>,
    payload: &Value,
) -> Result<Value, String> {
    let shell_id = payload["shellId"].as_str().unwrap_or("").to_owned();
    let target_task_id = normalized_target_task(&payload["target"])?;
    let root = app.data_root.clone();
    let records = app.session_records()?;
    let input = payload.clone();

    let target_for_blocking = target_task_id.clone();
    let (scope_shell_id, revision, turns, effects, missing_blocked) = blocking(move || {
        let mut tasks = open_task_store(&root)?;
        let scope = resolve_shell_scope(&root, &records, &mut tasks, &shell_id)?;
        let turns = resolve_turns_input(&root, &scope, &input)?;
        let mut effects = Vec::with_capacity(turns.len());
        let mut missing = Vec::new();
        for (sid, tid) in &turns {
            match lookup_turn_effective_task(&tasks, &root, sid, tid)? {
                None => {
                    missing.push(json!({
                        "sessionId": sid,
                        "turnId": tid,
                        "reason": "turn_not_found",
                    }));
                    effects.push(json!({
                        "sessionId": sid,
                        "turnId": tid,
                        "fromTaskId": null,
                        "toTaskId": target_for_blocking,
                        "changed": true,
                    }));
                }
                Some(from) => {
                    let changed = from.as_deref() != Some(target_for_blocking.as_str());
                    effects.push(json!({
                        "sessionId": sid,
                        "turnId": tid,
                        "fromTaskId": from,
                        "toTaskId": target_for_blocking,
                        "changed": changed,
                    }));
                }
            }
        }
        Ok((scope.shell_id, scope.revision, turns, effects, missing))
    })
    .await?;

    let busy_blocked = detect_busy_turns(app, &turns).await;
    let mut blocked = missing_blocked;
    blocked.extend(busy_blocked);

    let changed = effects.iter().filter(|e| e["changed"] == true).count();
    let token = preview_token_for(&scope_shell_id, &revision, &turns, &target_task_id);
    Ok(json!({
        "previewToken": token,
        "shellId": scope_shell_id,
        "scopeRevision": revision,
        "target": { "taskId": target_task_id },
        "effects": effects,
        "blocked": blocked,
        "changed": changed,
        "capabilities": {
            "applicable": blocked.is_empty(),
        },
    }))
}

pub(super) async fn task_operations_apply(
    app: &Arc<App>,
    payload: &Value,
) -> Result<Value, String> {
    let client_msg_id = valid_id(&payload["clientMsgId"])
        .ok_or_else(|| rule_err("invalid_input", 400, "invalid clientMsgId", None, None))?;
    let shell_id = payload["shellId"].as_str().unwrap_or("").to_owned();
    let target_task_id = normalized_target_task(&payload["target"])?;
    let queue_requested = payload["queue"] == true;
    let expected_revision = payload["expectedRevision"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let preview_token = payload["previewToken"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    // Step 1: resolve scope, turns, and idempotency check.
    let root = app.data_root.clone();
    let records = app.session_records()?;
    let input = payload.clone();
    let sid_for_resolve = shell_id.clone();
    let tid_for_resolve = target_task_id.clone();
    let client_for_resolve = client_msg_id.clone();

    enum PreApply {
        Done(Value),
        Proceed {
            key: String,
            fingerprint: String,
            turns: Vec<(String, String)>,
        },
    }

    let pre = blocking(move || {
        let mut tasks = open_task_store(&root)?;
        let scope = resolve_shell_scope(&root, &records, &mut tasks, &sid_for_resolve)?;
        let turns = resolve_turns_input(&root, &scope, &input)?;
        let key = op_storage_key(&scope.shell_id, &client_for_resolve);
        let fp_seed = json!({
            "turns": turns_to_json(&turns),
            "target": { "taskId": tid_for_resolve },
        });
        let fingerprint = sha256_hex(fp_seed.to_string().as_bytes());
        let existing = store_get(&tasks, "task-op", &key)?;
        if existing.is_object() {
            if existing["fingerprint"].as_str() != Some(fingerprint.as_str()) {
                return Err(rule_err(
                    "idempotency_conflict",
                    409,
                    "This operation id was used for a different change",
                    None,
                    None,
                ));
            }
            if matches!(existing["status"].as_str(), Some("applied" | "reverted")) {
                return Ok(PreApply::Done(public_operation(&existing)));
            }
        }
        Ok(PreApply::Proceed {
            key,
            fingerprint,
            turns,
        })
    })
    .await?;

    let (key, fingerprint, turns) = match pre {
        PreApply::Done(result) => return Ok(result),
        PreApply::Proceed {
            key,
            fingerprint,
            turns,
        } => (key, fingerprint, turns),
    };

    // Step 2: check live busy turns outside spawn_blocking.
    let busy_blocked = detect_busy_turns(app, &turns).await;

    // Step 3: validate revision, previewToken, target task, and commit.
    let root = app.data_root.clone();
    let records = app.session_records()?;
    let turns_clone = turns.clone();
    let target_clone = target_task_id.clone();
    let shell_clone = shell_id.clone();

    let (public_op, affected_sessions, was_applied) = blocking(move || {
        let mut tasks = open_task_store(&root)?;
        let scope = resolve_shell_scope(&root, &records, &mut tasks, &shell_clone)?;
        if let Some(expected) = expected_revision.as_deref() {
            if expected != scope.revision {
                return Err(rule_err(
                    "scope_revision_conflict",
                    409,
                    "The conversation changed since this change was previewed",
                    None,
                    None,
                ));
            }
        }
        let existing = store_get(&tasks, "task-op", &key)?;
        let now = now_ms();
        if !busy_blocked.is_empty() {
            if queue_requested {
                if existing["status"].as_str() == Some("queued") {
                    return Ok((public_operation(&existing), Vec::new(), false));
                }
                let row = json!({
                    "id": existing["id"].as_str().unwrap_or(&key),
                    "shellId": scope.shell_id,
                    "kind": "assign",
                    "status": "queued",
                    "clientMsgId": client_msg_id,
                    "fingerprint": fingerprint,
                    "targetTaskId": target_clone,
                    "turns": turns_to_json(&turns_clone),
                    "blocked": busy_blocked,
                    "createdAt": existing.get("createdAt").filter(|v| !v.is_null()).cloned().unwrap_or_else(|| json!(now)),
                    "queuedAt": now,
                });
                store_set(&mut tasks, "task-op", &key, &row)?;
                return Ok((public_operation(&row), Vec::new(), false));
            }
            return Err(rule_err(
                "turn_busy",
                409,
                "Wait for the running turn to finish before changing its attribution",
                None,
                None,
            ));
        }

        // Verify all turns exist and collect effects/previous.
        let mut effects = Vec::with_capacity(turns_clone.len());
        let mut previous = Vec::with_capacity(turns_clone.len());
        for (sid, tid) in &turns_clone {
            let Some(from) = lookup_turn_effective_task(&tasks, &root, sid, tid)? else {
                return Err(rule_err(
                    "turn_not_found",
                    404,
                    "A referenced turn does not exist in this conversation",
                    None,
                    None,
                ));
            };
            let from_title = from
                .as_deref()
                .and_then(|fid| task_title(&tasks, fid));
            let changed = from.as_deref() != Some(target_clone.as_str());
            effects.push(json!({
                "sessionId": sid,
                "turnId": tid,
                "fromTaskId": from,
                "toTaskId": target_clone,
                "changed": changed,
            }));
            previous.push(json!({
                "sessionId": sid,
                "turnId": tid,
                "taskId": from,
                "taskName": from_title,
            }));
        }

        if let Some(token) = preview_token.as_deref() {
            let current_token =
                preview_token_for(&scope.shell_id, &scope.revision, &turns_clone, &target_clone);
            if token != current_token {
                return Err(rule_err(
                    "preview_stale",
                    409,
                    "The preview is no longer current; preview again",
                    None,
                    None,
                ));
            }
        }

        // Verify target task exists and belongs to the same project.
        let target_task = store_get(&tasks, "task", &target_clone)?;
        if !target_task.is_object() {
            return Err(rule_err(
                "task_not_found",
                404,
                "Target task not found",
                None,
                None,
            ));
        }
        let target_dir = target_task["dirId"].as_str().unwrap_or("");
        if !scope.dir_id.is_empty() && !target_dir.is_empty() && target_dir != scope.dir_id {
            return Err(rule_err(
                "project_mismatch",
                403,
                "Target task belongs to a different project",
                None,
                None,
            ));
        }
        let target_title = target_task["title"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let record = json!({
            "id": key,
            "shellId": scope.shell_id,
            "kind": "assign",
            "status": "applied",
            "clientMsgId": client_msg_id,
            "fingerprint": fingerprint,
            "targetTaskId": target_clone,
            "previous": previous,
            "effects": effects,
            "createdAt": existing.get("createdAt").filter(|v| !v.is_null()).cloned().unwrap_or_else(|| json!(now)),
            "queuedAt": existing.get("queuedAt").cloned().unwrap_or(Value::Null),
            "appliedAt": now,
        });

        with_tx(&mut tasks, |tx| {
            if existing["status"].as_str() == Some("queued") {
                let current = store_get(tx, "task-op", &key)?;
                if current["status"].as_str() != Some("queued") {
                    return Err(rule_err(
                        "operation_cancelled",
                        409,
                        "This queued change was withdrawn",
                        None,
                        None,
                    ));
                }
            }
            // Ensure target task is linked to this shell.
            let link_key = format!("{}:{}", scope.shell_id, target_clone);
            if store_get(tx, "link", &link_key)?.is_null() {
                store_set(
                    tx,
                    "link",
                    &link_key,
                    &json!({ "shellId": scope.shell_id, "taskId": target_clone }),
                )?;
            }
            for (sid, tid) in &turns_clone {
                store_set(
                    tx,
                    "turn-attr",
                    &format!("{sid}:{tid}"),
                    &json!({
                        "sessionId": sid,
                        "turnId": tid,
                        "taskId": target_clone,
                        "taskName": target_title,
                        "operationId": key,
                        "updatedAt": now,
                    }),
                )?;
            }
            store_set(tx, "task-op", &key, &record)?;
            Ok(())
        })?;

        let mut affected: Vec<String> = turns_clone
            .iter()
            .map(|(sid, _)| sid.clone())
            .collect();
        affected.sort();
        affected.dedup();
        Ok((public_operation(&record), affected, true))
    })
    .await?;

    if was_applied {
        let op_id = public_op["id"].as_str().unwrap_or("").to_owned();
        for sid in affected_sessions {
            owner::publish(
                app,
                &sid,
                json!({
                    "type": "task_attribution_updated",
                    "operationId": op_id,
                    "kind": "applied",
                }),
            );
        }
    }
    Ok(public_op)
}

pub(super) async fn task_operations_get(app: &Arc<App>, payload: &Value) -> Result<Value, String> {
    let operation_id = payload["operationId"].as_str().unwrap_or("").to_owned();
    let root = app.data_root.clone();
    blocking(move || {
        let mut tasks = open_task_store(&root)?;
        let (_, row) = find_operation_entry(&mut tasks, &operation_id)?;
        Ok(public_operation(&row))
    })
    .await
}

pub(super) async fn task_operations_cancel(
    app: &Arc<App>,
    payload: &Value,
) -> Result<Value, String> {
    let operation_id = payload["operationId"].as_str().unwrap_or("").to_owned();
    let cancel_client_id = payload
        .get("clientMsgId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let root = app.data_root.clone();
    blocking(move || {
        let mut tasks = open_task_store(&root)?;
        let (key, row) = find_operation_entry(&mut tasks, &operation_id)?;
        if row["status"].as_str() == Some("cancelled") {
            return Ok(public_operation(&row));
        }
        if row["status"].as_str() != Some("queued") {
            return Err(rule_err(
                "operation_not_queued",
                409,
                "Only queued operations can be cancelled",
                None,
                None,
            ));
        }
        let mut next = row.clone();
        next["status"] = json!("cancelled");
        next["resolvedAt"] = json!(now_ms());
        next["cancelClientMsgId"] = cancel_client_id.map(Value::String).unwrap_or(Value::Null);
        store_set(&mut tasks, "task-op", &key, &next)?;
        Ok(public_operation(&next))
    })
    .await
}

pub(super) async fn task_operations_undo(app: &Arc<App>, payload: &Value) -> Result<Value, String> {
    let operation_id = payload["operationId"].as_str().unwrap_or("").to_owned();
    let undo_client_id = match payload.get("clientMsgId") {
        None | Some(Value::Null) => format!("undo_{operation_id}"),
        Some(value) => valid_id(value)
            .ok_or_else(|| rule_err("invalid_input", 400, "invalid clientMsgId", None, None))?,
    };
    let root = app.data_root.clone();
    let (public_op, affected_sessions) = blocking(move || {
        let mut tasks = open_task_store(&root)?;
        let (key, record) = find_operation_entry(&mut tasks, &operation_id)?;
        if record["status"].as_str() != Some("applied") {
            return Err(rule_err(
                "operation_not_applied",
                409,
                "This change is not applied",
                None,
                None,
            ));
        }
        let previous = record["previous"].as_array().cloned().unwrap_or_default();
        let rec_id = record["id"].as_str().unwrap_or(&key).to_owned();
        let mut conflicts = Vec::new();
        for item in &previous {
            let sid = item["sessionId"].as_str().unwrap_or("");
            let tid = item["turnId"].as_str().unwrap_or("");
            let current = store_get(&tasks, "turn-attr", &format!("{sid}:{tid}"))?;
            if current["operationId"].as_str() == Some(rec_id.as_str()) {
                continue;
            }
            if item["taskId"].is_null() && current.is_null() {
                continue;
            }
            conflicts.push(json!({
                "sessionId": sid,
                "turnId": tid,
                "reason": "changed_after_operation",
            }));
        }
        if !conflicts.is_empty() {
            return Err(rule_err(
                "undo_conflict",
                409,
                "These turns changed after this operation",
                Some(Value::Array(conflicts)),
                None,
            ));
        }

        let now = now_ms();
        let mut affected = Vec::new();
        let updated = with_tx(&mut tasks, |tx| {
            for item in &previous {
                let sid = item["sessionId"].as_str().unwrap_or("");
                let tid = item["turnId"].as_str().unwrap_or("");
                if !sid.is_empty() {
                    affected.push(sid.to_owned());
                }
                let attr_key = format!("{sid}:{tid}");
                if let Some(prev_task_id) = item["taskId"].as_str().filter(|s| !s.is_empty()) {
                    let prev_name = item["taskName"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .or_else(|| task_title(tx, prev_task_id));
                    store_set(
                        tx,
                        "turn-attr",
                        &attr_key,
                        &json!({
                            "sessionId": sid,
                            "turnId": tid,
                            "taskId": prev_task_id,
                            "taskName": prev_name,
                            "operationId": format!("undo:{rec_id}"),
                            "updatedAt": now,
                        }),
                    )?;
                } else {
                    let cur = store_get(tx, "turn-attr", &attr_key)?;
                    if cur["operationId"].as_str() == Some(rec_id.as_str()) {
                        store_remove(tx, "turn-attr", &attr_key)?;
                    }
                }
            }
            let mut next = record.clone();
            next["status"] = json!("reverted");
            next["undoneAt"] = json!(now);
            next["undoClientMsgId"] = json!(undo_client_id);
            store_set(tx, "task-op", &key, &next)?;
            Ok(next)
        })?;
        affected.sort();
        affected.dedup();
        Ok((public_operation(&updated), affected))
    })
    .await?;

    let op_id = public_op["id"].as_str().unwrap_or("").to_owned();
    for sid in affected_sessions {
        owner::publish(
            app,
            &sid,
            json!({
                "type": "task_attribution_updated",
                "operationId": op_id,
                "kind": "reverted",
            }),
        );
    }
    Ok(public_op)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn op_storage_key_is_deterministic_and_scoped() {
        let a = op_storage_key("shell_1", "msg_1");
        let b = op_storage_key("shell_1", "msg_1");
        let c = op_storage_key("shell_2", "msg_1");
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert!(a.starts_with("op_"));
    }

    #[test]
    fn public_operation_returns_null_for_non_objects_and_projects_known_fields() {
        assert_eq!(public_operation(&Value::Null), Value::Null);
        let projected = public_operation(&json!({
            "id": "op_1",
            "status": "applied",
            "secretInternal": "drop-me",
        }));
        assert_eq!(projected["id"], "op_1");
        assert_eq!(projected["status"], "applied");
        assert!(projected.get("secretInternal").is_none());
    }
}

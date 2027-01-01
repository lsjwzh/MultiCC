//! Task separation suggestion query and decision handlers (`separation-latest`, `separation-decide`).

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use multicc_core::chat_history_file;
use multicc_core::docs_memory_routes::WORKTREE_SUBDIR;
use multicc_core::js::{self, JsString, JsValue as V};
use multicc_core::session_records::iso_timestamp_now;
use multicc_core::task_store::TaskStore;
use serde_json::{json, Value};

use crate::app::{now_ms, App};
use crate::ws_chat_native::{first_tasks, lifecycle as owner};

use super::{
    blocking, encode_uri_component, git_cmd, id_hash, is_board_archived, is_board_deleted,
    open_task_store, read_board, read_transcript_values, rule_err, store_get, store_list,
    store_remove, store_set, with_tx,
};

fn separation_source(
    tasks: &TaskStore,
    session_id: &str,
    receipt_id: &str,
) -> Result<(Value, Value, Value), String> {
    let receipt = store_get(tasks, "receipt", receipt_id)?;
    let source = if receipt.is_object() {
        store_get(tasks, "task", receipt["taskId"].as_str().unwrap_or(""))?
    } else {
        Value::Null
    };
    if !source.is_object() || source["sessionId"].as_str() != Some(session_id) {
        return Err(rule_err(
            "separation_not_found",
            404,
            "Separation suggestion not found",
            None,
            None,
        ));
    }
    let shell = store_get(tasks, "shell", receipt["shellId"].as_str().unwrap_or(""))?;
    Ok((receipt, source, shell))
}

fn separation_usable_shell(
    board: &Value,
    suggestion: &Value,
    source: &Value,
    shell: &Value,
) -> bool {
    let src_id = source["id"].as_str().unwrap_or("");
    if src_id.is_empty() || is_board_deleted(board, src_id) || is_board_archived(board, src_id) {
        return false;
    }
    shell.get("currentTaskId") == Some(&source["id"])
        && shell.get("cursorReceiptId") == Some(&suggestion["receiptId"])
        && shell.get("cursorVersion") == Some(&suggestion["cursorVersion"])
}

fn separation_is_current(
    tasks: &TaskStore,
    root: &Path,
    board: &Value,
    suggestion: &Value,
    anchored: bool,
) -> bool {
    let sid = suggestion["sessionId"].as_str().unwrap_or("");
    let rid = suggestion["receiptId"].as_str().unwrap_or("");
    let Ok((_, source, shell)) = separation_source(tasks, sid, rid) else {
        return false;
    };
    if !separation_usable_shell(board, suggestion, &source, &shell) {
        return false;
    }
    let history = read_transcript_values(root, source["sessionId"].as_str().unwrap_or(""));
    let anchor = suggestion["anchorMessageId"].as_str().unwrap_or("");
    if anchored {
        return history.iter().any(|m| m["id"].as_str() == Some(anchor));
    }
    for m in history.iter().rev() {
        let role = m["role"].as_str().unwrap_or("");
        let has_content = match &m["content"] {
            Value::String(s) => !s.is_empty(),
            Value::Array(a) => !a.is_empty(),
            Value::Null | Value::Bool(false) => false,
            _ => true,
        };
        if matches!(role, "user" | "assistant") && has_content {
            return m["id"].as_str() == Some(anchor);
        }
    }
    false
}

fn separation_split_alive(
    tasks: &TaskStore,
    root: &Path,
    board: &Value,
    suggestion: &Value,
) -> bool {
    let sid = suggestion["sessionId"].as_str().unwrap_or("");
    let rid = suggestion["receiptId"].as_str().unwrap_or("");
    let Ok((_, source, _)) = separation_source(tasks, sid, rid) else {
        return false;
    };
    let src_id = source["id"].as_str().unwrap_or("");
    if src_id.is_empty() || is_board_deleted(board, src_id) || is_board_archived(board, src_id) {
        return false;
    }
    let Some(target_id) = suggestion["taskId"].as_str().filter(|s| !s.is_empty()) else {
        return false;
    };
    let target = store_get(tasks, "task", target_id).unwrap_or(Value::Null);
    if !target.is_object()
        || is_board_deleted(board, target_id)
        || is_board_archived(board, target_id)
    {
        return false;
    }
    let history = read_transcript_values(root, source["sessionId"].as_str().unwrap_or(""));
    let anchor = suggestion["anchorMessageId"].as_str().unwrap_or("");
    history
        .iter()
        .any(|m| m["id"].as_str() == Some(anchor) || m["taskId"].as_str() == Some(target_id))
}

fn separation_public(tasks: &TaskStore, root: &Path, board: &Value, suggestion: &Value) -> Value {
    let has_task_id = suggestion["taskId"].as_str().is_some_and(|s| !s.is_empty());
    let deferred = suggestion
        .get("deferredAt")
        .is_some_and(|v| !v.is_null() && v != &Value::Bool(false) && v != &json!(0));
    let blocked = suggestion["phase"].as_str() == Some("blocked");

    if !has_task_id {
        let valid = separation_is_current(tasks, root, board, suggestion, false);
        if !valid && blocked && separation_is_current(tasks, root, board, suggestion, true) {
            let mut out = suggestion.clone();
            out["deferred"] = json!(true);
            out["stale"] = json!(false);
            return out;
        }
        if !valid {
            if deferred {
                let mut out = suggestion.clone();
                out["deferred"] = json!(true);
                out["stale"] = json!(true);
                return out;
            }
            return Value::Null;
        }
        if deferred {
            let mut out = suggestion.clone();
            out["deferred"] = json!(true);
            out["stale"] = json!(false);
            return out;
        }
        return suggestion.clone();
    }

    let parked = deferred || blocked;
    let alive = separation_split_alive(tasks, root, board, suggestion);
    if !alive && !parked {
        return Value::Null;
    }
    if parked {
        let mut out = suggestion.clone();
        out["deferred"] = json!(true);
        out["stale"] = json!(!alive);
        return out;
    }
    suggestion.clone()
}

pub(super) async fn separation_latest(app: &Arc<App>, payload: &Value) -> Result<Value, String> {
    let session_id = payload["sessionId"].as_str().unwrap_or("").to_owned();
    let root = app.data_root.clone();
    blocking(move || {
        let mut tasks = open_task_store(&root)?;
        let rows = store_list(&mut tasks, "task-separation")?;
        let Some(latest) = rows
            .into_iter()
            .rfind(|r| r["sessionId"].as_str() == Some(session_id.as_str()))
        else {
            return Ok(Value::Null);
        };
        if latest["state"].as_str() != Some("pending") {
            return Ok(Value::Null);
        }
        let board = read_board(&root);
        Ok(separation_public(&tasks, &root, &board, &latest))
    })
    .await
}

fn select_separation_messages(
    history: &[Value],
    suggestion: &Value,
    receipt: &Value,
) -> Vec<Value> {
    let anchor = suggestion["anchorMessageId"].as_str().unwrap_or("");
    let end = history
        .iter()
        .position(|m| m["id"].as_str() == Some(anchor));
    let candidates = match end {
        Some(idx) => &history[..=idx],
        None => history,
    };
    let turn_id = suggestion["turnId"].as_str().filter(|s| !s.is_empty());
    let receipt_id = receipt["id"].as_str().filter(|s| !s.is_empty());
    let mut selected: Vec<Value> = candidates
        .iter()
        .filter(|m| {
            if let Some(tid) = turn_id {
                m["turnId"].as_str() == Some(tid)
            } else if let Some(rid) = receipt_id {
                m["clientMsgId"].as_str() == Some(rid)
            } else {
                false
            }
        })
        .cloned()
        .collect();
    if selected.is_empty() {
        if let Some(idx) = end {
            if history[idx]["turnId"].as_str().unwrap_or("").is_empty() {
                let mut start = 0usize;
                for (i, m) in candidates.iter().enumerate() {
                    if m["role"].as_str() == Some("user") {
                        start = i;
                    }
                }
                selected = candidates[start..].to_vec();
            }
        }
    }
    if let Some(target_task_id) = suggestion["taskId"].as_str().filter(|s| !s.is_empty()) {
        let mut seen: HashSet<String> = selected
            .iter()
            .filter_map(|m| m["id"].as_str().map(str::to_owned))
            .collect();
        for m in history {
            if m["taskId"].as_str() == Some(target_task_id) {
                let mid = m["id"].as_str().unwrap_or("").to_owned();
                if seen.insert(mid) {
                    selected.push(m.clone());
                }
            }
        }
        let order: HashMap<&str, usize> = history
            .iter()
            .enumerate()
            .filter_map(|(idx, m)| m["id"].as_str().map(|id| (id, idx)))
            .collect();
        selected.sort_by_key(|m| {
            m["id"]
                .as_str()
                .and_then(|id| order.get(id).copied())
                .unwrap_or(usize::MAX)
        });
    }
    selected
        .into_iter()
        .filter(|m| {
            let role = m["role"].as_str().unwrap_or("");
            let has_content = match &m["content"] {
                Value::String(s) => !s.is_empty(),
                Value::Array(a) => !a.is_empty(),
                Value::Null | Value::Bool(false) => false,
                _ => true,
            };
            matches!(role, "user" | "assistant") && has_content && m["displayOnly"] != true
        })
        .collect()
}

pub(super) async fn separation_decide(app: &Arc<App>, payload: &Value) -> Result<Value, String> {
    let session_id = payload["sessionId"].as_str().unwrap_or("").to_owned();
    let suggestion_id = payload["suggestionId"].as_str().unwrap_or("").to_owned();
    let decision = payload["decision"].as_str().unwrap_or("").to_owned();
    if !matches!(decision.as_str(), "separate" | "keep" | "defer") {
        return Err(rule_err(
            "invalid_input",
            400,
            "decision must be separate, keep or defer",
            None,
            None,
        ));
    }

    let root = app.data_root.clone();
    let sid_check = session_id.clone();
    let sug_check = suggestion_id.clone();
    let dec_check = decision.clone();
    let precheck = blocking(move || {
        let mut tasks = open_task_store(&root)?;
        let suggestion = store_get(&tasks, "task-separation", &sug_check)?;
        if !suggestion.is_object() || suggestion["sessionId"].as_str() != Some(sid_check.as_str()) {
            return Err(rule_err(
                "separation_not_found",
                404,
                "Separation suggestion not found",
                None,
                None,
            ));
        }
        let now = now_ms();
        if dec_check == "defer" {
            let mut next = suggestion.clone();
            if next.get("deferredAt").is_none_or(Value::is_null) {
                next["deferredAt"] = json!(now);
            }
            next["deferCount"] = json!(next["deferCount"].as_i64().unwrap_or(0) + 1);
            store_set(&mut tasks, "task-separation", &sug_check, &next)?;
            return Ok(Some(json!({
                "ok": true,
                "decision": "defer",
                "id": sug_check,
                "deferred": true,
            })));
        }
        let state = suggestion["state"].as_str().unwrap_or("");
        if state == "separated" {
            if dec_check != "separate" {
                return Err(rule_err(
                    "separation_already_resolved",
                    409,
                    "Separation suggestion was already resolved",
                    None,
                    None,
                ));
            }
            return Ok(Some(
                suggestion
                    .get("result")
                    .cloned()
                    .unwrap_or_else(|| json!({ "ok": true, "decision": "separate" })),
            ));
        }
        if state == "kept" {
            if dec_check == "keep" {
                return Ok(Some(json!({ "ok": true, "decision": "keep" })));
            }
            if suggestion["taskId"].as_str().unwrap_or("").is_empty() {
                return Err(rule_err(
                    "separation_already_resolved",
                    409,
                    "Separation suggestion was already resolved",
                    None,
                    None,
                ));
            }
        }
        if dec_check == "keep" {
            if let Some(tid) = suggestion["taskId"].as_str().filter(|s| !s.is_empty()) {
                let task = store_get(&tasks, "task", tid)?;
                if task.is_object() && task["embedded"] != true {
                    return Err(rule_err(
                        "separation_already_confirmed",
                        409,
                        "Separation was already confirmed; retry to finish creating the task",
                        None,
                        None,
                    ));
                }
            }
            let mut next = suggestion.clone();
            next["state"] = json!("kept");
            next["resolvedAt"] = json!(now);
            store_set(&mut tasks, "task-separation", &sug_check, &next)?;
            return Ok(Some(json!({ "ok": true, "decision": "keep" })));
        }
        Ok(None)
    })
    .await?;

    if let Some(answer) = precheck {
        owner::publish(
            app,
            &session_id,
            json!({ "type": "task_separation_updated", "sessionId": session_id }),
        );
        return Ok(answer);
    }

    // decision == "separate": verify source session is not actively streaming/working.
    let live = owner::live(app, &session_id).await;
    if live["streaming"] == true || live["working"] == true {
        return Err(rule_err(
            "task_busy",
            409,
            "The source task is currently busy",
            None,
            None,
        ));
    }

    let source_record = owner::read_record(app, &session_id).await?;
    let root = app.data_root.clone();
    let sid_sep = session_id.clone();
    let sug_sep = suggestion_id.clone();

    let result = owner::write_records(app, move |session_records| {
        let mut tasks = open_task_store(&root)?;
        let suggestion = store_get(&tasks, "task-separation", &sug_sep)?;
        if !suggestion.is_object() || suggestion["sessionId"].as_str() != Some(sid_sep.as_str()) {
            return Err(rule_err(
                "separation_not_found",
                404,
                "Separation suggestion not found",
                None,
                None,
            ));
        }
        let board = read_board(&root);
        let has_task_id = suggestion["taskId"].as_str().is_some_and(|s| !s.is_empty());
        let alive = if has_task_id {
            separation_split_alive(&tasks, &root, &board, &suggestion)
        } else {
            separation_is_current(&tasks, &root, &board, &suggestion, false)
                || (suggestion["phase"].as_str() == Some("blocked")
                    && separation_is_current(&tasks, &root, &board, &suggestion, true))
        };
        if !alive {
            return Err(rule_err(
                "separation_stale",
                409,
                "The conversation has advanced; this suggestion has expired",
                None,
                None,
            ));
        }

        let rid = suggestion["receiptId"].as_str().unwrap_or("");
        let (receipt, src_task, _) = separation_source(&tasks, &sid_sep, rid)?;
        let dir_id = src_task["dirId"].as_str().unwrap_or("").to_owned();
        if dir_id.is_empty() {
            return Err(rule_err(
                "directory_missing",
                404,
                "Source task directory not found",
                None,
                None,
            ));
        }
        let directory = session_records
            .directory(&JsString::from(dir_id.as_str()))?
            .map(|d| js::to_serde(&d))
            .ok_or_else(|| {
                rule_err(
                    "directory_missing",
                    404,
                    "Source task directory not found",
                    None,
                    None,
                )
            })?;
        let dir_path = directory["path"].as_str().unwrap_or("");
        let existing_task = suggestion["taskId"]
            .as_str()
            .filter(|s| !s.is_empty())
            .and_then(|tid| store_get(&tasks, "task", tid).ok())
            .filter(Value::is_object);
        let legacy = existing_task.is_none();
        let target_task_id = match &existing_task {
            Some(t) => t["id"].as_str().unwrap_or("").to_owned(),
            None => id_hash("tsk_", &json!(sug_sep), 32),
        };
        let target_session_id = match &existing_task {
            Some(t) => t["sessionId"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    format!(
                        "task-{}",
                        target_task_id
                            .strip_prefix("tsk_")
                            .unwrap_or(&target_task_id)
                    )
                }),
            None => format!(
                "task-{}",
                target_task_id
                    .strip_prefix("tsk_")
                    .unwrap_or(&target_task_id)
            ),
        };
        let target_shell_id = id_hash("sh_", &json!(target_session_id), 24);
        let now = now_ms();
        let title = suggestion["title"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("新任务")
            .to_owned();
        let src_head = source_record["worktreePath"]
            .as_str()
            .map(Path::new)
            .filter(|p| p.is_dir())
            .and_then(|p| git_cmd(p, &["rev-parse", "--verify", "HEAD"]).ok());

        let worktree_path = Path::new(dir_path)
            .join(WORKTREE_SUBDIR)
            .join(&target_session_id);
        let branch = format!("multicc/{target_session_id}");
        let created_iso = iso_timestamp_now();

        // Ensure target session record exists in SessionRecords.
        let cli = source_record["cli"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("claude")
            .to_owned();
        let mut session_rec = json!({
            "id": target_session_id,
            "dirId": dir_id,
            "kind": "chat",
            "cli": cli,
            "label": title,
            "autoContinue": true,
            "autoCommit": true,
            "autoSync": true,
            "taskBoundTaskId": target_task_id,
            "workspaceState": "planned",
            "workspaceBaseCommit": src_head,
            "worktreePath": worktree_path.to_string_lossy(),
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
            if let Some(val) = source_record.get(key).filter(|v| !v.is_null()) {
                session_rec[key] = val.clone();
            }
        }
        let target_key = JsString::from(target_session_id.as_str());
        owner::transact_session(
            session_records,
            "task-shell.separation",
            &target_session_id,
            |tables| {
                if tables.sessions.get(&target_key).is_none() {
                    tables.sessions.insert(js::from_serde(&session_rec))?;
                }
                Ok(())
            },
        )?;

        // Seed matching messages into target transcript and hide them in source.
        let src_history = read_transcript_values(&root, &sid_sep);
        let selected = select_separation_messages(&src_history, &suggestion, &receipt);
        let history_root = root.join("chat_history");
        let target_transcript =
            chat_history_file::transcript_path(&history_root, &target_session_id);
        let mut target_rows: Vec<V> =
            chat_history_file::read_transcript(&target_transcript).unwrap_or_default();
        let mut seeded_messages = 0usize;
        let mut landed_ids: Vec<String> = Vec::new();
        for msg in selected {
            let src_msg_id = msg["id"].as_str().unwrap_or("").to_owned();
            let already = target_rows.iter().any(|row| {
                row.get("sourceSessionId") == Some(&V::from(sid_sep.as_str()))
                    && row.get("sourceMessageId") == Some(&V::from(src_msg_id.as_str()))
            });
            if already {
                if !src_msg_id.is_empty() {
                    landed_ids.push(src_msg_id);
                }
                continue;
            }
            let mut copy = msg.clone();
            copy["taskId"] = json!(target_task_id);
            copy["sourceSessionId"] = json!(sid_sep);
            copy["sourceMessageId"] = json!(src_msg_id);
            if copy.get("contextMessageId").is_none_or(Value::is_null) {
                copy["contextMessageId"] = json!(format!("{sid_sep}:{src_msg_id}"));
            }
            copy["importedBy"] = json!(sug_sep);
            copy["importedAt"] = json!(now);
            target_rows.push(js::from_serde(&copy));
            seeded_messages += 1;
            if !src_msg_id.is_empty() {
                landed_ids.push(src_msg_id);
            }
        }
        if seeded_messages > 0 {
            let (encoded, _) = chat_history_file::encode_rows(&target_rows);
            multicc_core::state_file::write_bytes_atomic(
                &target_transcript,
                &encoded,
                0o600,
                0o700,
            )
            .map_err(|e| e.to_string())?;
            multicc_core::chat_history_index_db::note_mutation();
        }
        if !landed_ids.is_empty() {
            let vis_path = chat_history_file::visibility_path(&history_root, &sid_sep);
            let mut hidden = chat_history_file::read_hidden_ids(&vis_path).unwrap_or_default();
            for mid in &landed_ids {
                hidden.insert(JsString::from(mid.as_str()));
            }
            let _ = chat_history_file::write_hidden_ids(&vis_path, &hidden);
        }

        let url = format!(
            "/air?dir={}&task={}",
            encode_uri_component(&dir_id),
            encode_uri_component(&target_task_id)
        );
        let sep_result = json!({
            "ok": true,
            "decision": "separate",
            "taskId": target_task_id,
            "sessionId": target_session_id,
            "seededMessages": seeded_messages,
            "movedUserInput": null,
            "url": url,
        });

        let baseline = json!({
            "commit": src_head,
            "branch": source_record["branch"],
            "sourceSessionId": sid_sep,
            "sourceWorkspace": source_record["worktreePath"],
        });

        let committed_task = with_tx(&mut tasks, |tx| {
            let task = if legacy {
                let mut runtime = src_task
                    .get("runtime")
                    .filter(|v| v.is_object())
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                for key in [
                    "cli",
                    "model",
                    "provider",
                    "providerSelection",
                    "effort",
                    "claudeWorkflow",
                    "preferSubtasks",
                    "agent",
                    "subagent",
                ] {
                    if let Some(val) = source_record.get(key) {
                        runtime[key] = val.clone();
                    }
                }
                let mut t = json!({
                    "id": target_task_id,
                    "dirId": dir_id,
                    "sessionId": target_session_id,
                    "ownerShellId": target_shell_id,
                    "title": title,
                    "status": "open",
                    "taskFirst": true,
                    "separatedFromTaskId": src_task["id"],
                    "embedded": false,
                    "ready": true,
                    "snapshotIds": [],
                    "forkBaseline": baseline,
                    "createdAt": now,
                    "updatedAt": now,
                    "runtime": runtime,
                });
                if let Some(emp) = src_task.get("assigneeEmployeeId").filter(|v| !v.is_null()) {
                    t["assigneeEmployeeId"] = emp.clone();
                    if let Some(snap) = src_task.get("assigneeSnapshot") {
                        t["assigneeSnapshot"] = snap.clone();
                    }
                }
                store_set(tx, "task", &target_task_id, &t)?;
                t
            } else {
                let mut t = existing_task.clone().unwrap_or_else(|| json!({}));
                let old_shell = t["ownerShellId"].as_str().unwrap_or("").to_owned();
                t["ownerShellId"] = json!(target_shell_id);
                t["sessionId"] = json!(target_session_id);
                t["embedded"] = json!(false);
                t["ready"] = json!(true);
                t["updatedAt"] = json!(now);
                if t.get("forkBaseline").is_none_or(Value::is_null) {
                    t["forkBaseline"] = baseline.clone();
                }
                store_set(tx, "task", &target_task_id, &t)?;
                if !old_shell.is_empty() && old_shell != target_shell_id {
                    let _ = store_remove(tx, "link", &format!("{old_shell}:{target_task_id}"));
                }
                t
            };

            if store_get(tx, "shell", &target_shell_id)?.is_null() {
                store_set(
                    tx,
                    "shell",
                    &target_shell_id,
                    &json!({
                        "id": target_shell_id,
                        "sourceSessionId": target_session_id,
                        "dirId": dir_id,
                        "standalone": true,
                        "currentTaskId": target_task_id,
                        "defaultTaskId": target_task_id,
                        "cursorVersion": 0,
                        "createdAt": task.get("createdAt").cloned().unwrap_or_else(|| json!(now)),
                        "updatedAt": now,
                    }),
                )?;
            }
            store_set(
                tx,
                "link",
                &format!("{target_shell_id}:{target_task_id}"),
                &json!({
                    "shellId": target_shell_id,
                    "taskId": target_task_id,
                }),
            )?;

            let mut updated_sug = suggestion.clone();
            updated_sug["taskId"] = json!(target_task_id);
            updated_sug["state"] = json!("separated");
            updated_sug["phase"] = json!("applied");
            updated_sug["resolvedAt"] = json!(now);
            updated_sug["lastError"] = Value::Null;
            updated_sug["result"] = sep_result.clone();
            store_set(tx, "task-separation", &sug_sep, &updated_sug)?;
            Ok(task)
        })?;

        // Best-effort board index update.
        let board_file = root.join("task_board.json");
        let mut board_doc = read_board(&root);
        let _ = first_tasks::index(&board_file, &mut board_doc, &committed_task);

        Ok(sep_result)
    })
    .await?;

    owner::publish(
        app,
        &session_id,
        json!({ "type": "task_separation_updated", "sessionId": session_id }),
    );
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separation_usable_shell_checks_board_status_and_cursor_alignment() {
        let board = json!({
            "tasks": {
                "tsk_live": { "id": "tsk_live", "status": "active" },
                "tsk_arch": { "id": "tsk_arch", "status": "archived" },
            },
            "deletedTaskIds": ["tsk_del"],
        });
        let suggestion = json!({ "receiptId": "rcpt_1", "cursorVersion": 3 });
        let live_source = json!({ "id": "tsk_live" });
        let matching_shell = json!({
            "currentTaskId": "tsk_live",
            "cursorReceiptId": "rcpt_1",
            "cursorVersion": 3,
        });
        assert!(separation_usable_shell(
            &board,
            &suggestion,
            &live_source,
            &matching_shell
        ));
        assert!(!separation_usable_shell(
            &board,
            &suggestion,
            &json!({ "id": "tsk_arch" }),
            &json!({ "currentTaskId": "tsk_arch", "cursorReceiptId": "rcpt_1", "cursorVersion": 3 })
        ));
        assert!(!separation_usable_shell(
            &board,
            &suggestion,
            &json!({ "id": "tsk_del" }),
            &json!({ "currentTaskId": "tsk_del", "cursorReceiptId": "rcpt_1", "cursorVersion": 3 })
        ));
        assert!(!separation_usable_shell(
            &board,
            &suggestion,
            &live_source,
            &json!({ "currentTaskId": "tsk_live", "cursorReceiptId": "rcpt_1", "cursorVersion": 4 })
        ));
    }
}

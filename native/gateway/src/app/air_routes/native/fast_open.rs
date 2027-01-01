//! Fast read-only path for `GET /api/air/tasks/:id/open`.
//!
//! Reads only the requested task from the stamp-cached board `Arc<Value>`,
//! single-row PK lookups from a pooled read-only `TaskStore`, and the 1-2
//! referenced session/directory records directly from `SessionRecords`.
//! Falls back to the full `Inputs::load` + `creation::bind` path whenever a
//! durable write or binding is required.
use super::{first, runtime, session_id, shared, text, truth, App, Failure, Result};
use multicc_core::{
    js::{self, JsString},
    task_domain::{board, cards, repository},
    task_store::TaskStore,
};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::{Arc, Mutex, OnceLock};

fn pending_visits() -> &'static Mutex<(HashSet<String>, bool)> {
    static PENDING: OnceLock<Mutex<(HashSet<String>, bool)>> = OnceLock::new();
    PENDING.get_or_init(|| Mutex::new((HashSet::new(), false)))
}

fn schedule_visit_and_seen(app: &Arc<App>, task_id: String) {
    let mut should_spawn = false;
    if let Ok(mut guard) = pending_visits().lock() {
        guard.0.insert(task_id);
        if !guard.1 {
            guard.1 = true;
            should_spawn = true;
        }
    }
    if !should_spawn {
        return;
    }
    let app = Arc::clone(app);
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        let ids: Vec<String> = match pending_visits().lock() {
            Ok(mut guard) => {
                guard.1 = false;
                guard.0.drain().collect()
            }
            Err(_) => return,
        };
        if ids.is_empty() {
            return;
        }
        let board_guard = app.task_routes_write.lock().await;
        let data_root = app.data_root.clone();
        let changed = tokio::task::spawn_blocking(move || -> bool {
            if let Ok(mut store) = shared::store(&data_root) {
                for id in &ids {
                    let _ = shared::store_call(&mut store, json!({"op":"retentionVisit","id":id}));
                }
            }
            if let Ok(mut board) = shared::read_board(&data_root) {
                let mut changed = false;
                let now = shared::now();
                for id in &ids {
                    let task = board::resolve(&board, id);
                    if task.is_null() {
                        continue;
                    }
                    let result = cards::attention(&json!({"action":"seen","task":task,"at":now}));
                    if result["changed"] == true {
                        board["tasks"][text(&task["id"])] = result["task"].clone();
                        changed = true;
                    }
                }
                if changed {
                    if let Err(error) = shared::persist(&data_root, &mut board) {
                        eprintln!("[multicc/air] async mark seen: {error}");
                        return false;
                    }
                    return true;
                }
            }
            false
        })
        .await
        .unwrap_or(false);
        drop(board_guard);
        if changed {
            if let Err(error) = super::refresh_after_write(&app).await {
                eprintln!("[multicc/air] refresh after async mark seen: {error}");
            }
        }
    });
}

/// Returns `Ok(Some(response))` on fast-path hit, `Ok(None)` if the caller
/// should fall back to the full `Inputs::load` + `creation::bind` path.
pub(super) async fn try_open(app: &Arc<App>, request: &Value) -> Result<Option<Value>> {
    let app_clone = Arc::clone(app);
    let raw_id = text(&request["taskId"]).to_owned();
    let explicit_visit = request.get("visit").and_then(Value::as_bool);
    let do_visit = explicit_visit.unwrap_or(true);
    let outcome = tokio::task::spawn_blocking(move || -> Result<Option<(Value, String, bool)>> {
        let board = repository::read_board_snapshot_arc(&app_clone.data_root.join("task_board.json"))?;
        let mut task = board::resolve(&board, &raw_id);
        let lookup_id = if !task.is_null() {
            text(&task["id"]).to_owned()
        } else {
            raw_id.clone()
        };
        let db_file = shared::store_file(&app_clone.data_root);
        let owner = app_clone.session_records()?;
        let res = TaskStore::with_pooled_reader(&db_file, |store| {
            let shell_task = store.delivery_record("task", &lookup_id).map_err(|e| e.to_string())?;
            let has_shell_task = !shell_task.is_null();
            let entry = if has_shell_task {
                shell_task
            } else {
                task.clone()
            };
            // Check whether creation::bind would need to materialize a session.
            if !task.is_null()
                && task["status"] != "archived"
                && !truth(&task["deleting"])
                && entry["ready"] != true
                && !truth(&task["chatSessionId"])
                && entry["embedded"] != true
            {
                return Ok(None);
            }
            if entry.is_null()
                || entry["embedded"] == true
                || (truth(&entry["separatedFromTaskId"]) && !truth(&entry["ready"]))
            {
                return Err("FAST_OPEN_404".to_owned());
            }
            if task.is_null() {
                task = entry.clone();
            }
            let task_id = text(&task["id"]).to_owned();
            let sid = first(session_id(&entry), session_id(&task)).clone();
            let mut want_sessions: Vec<String> = Vec::with_capacity(4);
            let mut push_sid = |s: &str| {
                if !s.is_empty() && !want_sessions.iter().any(|x| x == s) {
                    want_sessions.push(s.to_owned());
                }
            };
            push_sid(text(&sid));
            push_sid(text(&task["sessionId"]));
            push_sid(text(&task["chatSessionId"]));
            if let Some(refs) = task["refs"].as_array() {
                for r in refs {
                    push_sid(text(&r["sessionId"]));
                }
            }
            let board_dir = board::dir(&board, &task);
            let (sessions_map, directory) = owner
                .read(|tables| {
                    let mut map = serde_json::Map::new();
                    for id in &want_sessions {
                        if let Some(row) = tables.sessions.get(&JsString::from(id.as_str())) {
                            map.insert(id.clone(), js::to_serde(row));
                        }
                    }
                    let primary = map
                        .get(text(&sid))
                        .unwrap_or(&Value::Null);
                    let dir_id = if board_dir.is_null() {
                        primary["dirId"].clone()
                    } else {
                        board_dir.clone()
                    };
                    let dir = dir_id
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .and_then(|id| tables.directories.get(&JsString::from(id)))
                        .map(js::to_serde)
                        .unwrap_or(Value::Null);
                    (map, dir)
                })
                .map_err(|e| e.to_string())?;
            let record = sessions_map.get(text(&sid)).unwrap_or(&Value::Null);
            let access_records = Value::Object(serde_json::Map::new());
            let Some((access, roles)) = store.read_open_access_and_roles(
                &task_id,
                &entry,
                &task,
                &access_records,
                record,
                &directory,
                has_shell_task,
            )?
            else {
                return Ok(None);
            };
            let readonly = access["readOnly"] == true;
            let source_sid = &access["sourceSessionId"];
            let r = if readonly {
                let src_key = text(source_sid);
                if let Some(existing) = sessions_map.get(src_key) {
                    existing.clone()
                } else if !src_key.is_empty() {
                    owner
                        .session(&JsString::from(src_key))
                        .ok()
                        .flatten()
                        .map(|v| js::to_serde(&v))
                        .unwrap_or(Value::Null)
                } else {
                    Value::Null
                }
            } else {
                record.clone()
            };
            let allowed = r["kind"] == "chat"
                && r["taskExecutionSlot"] != true
                && !matches!(text(&r["type"]), "aux" | "gateway");
            let session = allowed.then(|| {
                json!({
                    "id": r["id"], "kind": "chat", "dirId": r["dirId"], "label": r["label"], "cli": r["cli"],
                    "cwd": first(&r["worktreePath"], &directory["path"]), "createdAt": r["createdAt"],
                    "taskBoundTaskId": r["taskBoundTaskId"], "autoCommit": r["autoCommit"] != false,
                    "autoSync": r["autoSync"] != false,
                })
            });
            let provider_names = crate::ws_chat_native::provider::provider_names_with_home(
                &app_clone.data_root,
                &app_clone.home_dir,
            );
            let provider_name = {
                let raw_pid = text(&r["provider"]);
                if let Some(name) = r["providerName"]
                    .as_str()
                    .filter(|n| !n.is_empty() && *n != raw_pid)
                {
                    json!(name)
                } else if !raw_pid.is_empty() {
                    if let Some(line) = multicc_core::provider_registry::NativeProviderLine::parse(raw_pid) {
                        json!(line.name())
                    } else if let Some(name) = provider_names.get(raw_pid) {
                        json!(name)
                    } else {
                        first(&r["providerName"], &r["provider"]).clone()
                    }
                } else {
                    first(&r["providerName"], &r["provider"]).clone()
                }
            };
            let agy_account_name = {
                let cli = text(&r["cli"]);
                let pending_cli = text(&r["pendingConfiguration"]["cli"]);
                let pinned = r["cliAccounts"]["agy"]
                    .as_str()
                    .map(str::trim)
                    .filter(|id| !id.is_empty());
                if cli != "agy" && pending_cli != "agy" && pinned.is_none() {
                    Value::Null
                } else {
                    let agy_home = multicc_core::agy_accounts::effective_home(&app_clone.home_dir);
                    multicc_core::agy_accounts::AgyAccountNameIndex::load(&agy_home)
                        .resolve(pinned)
                        .map(|n| json!(n))
                        .unwrap_or(Value::Null)
                }
            };
            let needs_seen = do_visit
                && cards::attention(&json!({"action":"seen","task":&task,"at":shared::now()}))["changed"]
                    == true;
            let body = json!({
                "ok": true,
                "taskId": task_id,
                "readOnly": readonly,
                "sessionId": sid,
                "sourceSessionId": source_sid,
                "configuration": allowed.then(|| runtime(&r, true, provider_name, agy_account_name)),
                "roleBindings": roles,
                "session": session,
            });
            Ok(Some((body, task_id, needs_seen)))
        });
        match res {
            Ok(Some(Some(inner))) => Ok(Some(inner)),
            Ok(Some(None)) | Ok(None) => Ok(None),
            Err(e) if e == "FAST_OPEN_404" => Err(Failure::new(404, "task_not_found", "任务不存在")),
            Err(e) => Err(Failure::from(e)),
        }
    })
    .await
    .map_err(|e| Failure::from(e.to_string()))??;

    let Some((body, task_id, needs_seen)) = outcome else {
        return Ok(None);
    };
    if do_visit || needs_seen {
        schedule_visit_and_seen(app, task_id);
    }
    Ok(Some(body))
}

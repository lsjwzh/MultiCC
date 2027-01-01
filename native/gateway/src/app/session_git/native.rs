//! Standalone implementation of the facts consumed by the shared Git routes.
use super::{field, non_empty_field, App};
use crate::app::{directory_list, task_routes::native as tasks};
use multicc_core::{
    js,
    session_git::{self, transactions},
    task_domain::{board, truth},
};
use serde_json::{json, Value};
use std::{
    path::{Component, Path},
    sync::Arc,
};
use tokio::{fs, io::AsyncReadExt};

pub(super) async fn snapshot(
    app: &App,
    sid: Option<&str>,
    did: Option<&str>,
    resolve_owner: bool,
) -> Option<(Value, Value)> {
    let sid = sid.map(str::to_owned);
    let did = did.map(str::to_owned);
    directory_list::read_records(app, move |tables| {
        let mut row = sid
            .as_ref()
            .and_then(|id| tables.sessions.get(&js::JsString::from(id.as_str())));
        if resolve_owner {
            if let Some(js::JsValue::String(owner)) = row
                .and_then(|value| value.get("workspaceOwnerSessionId"))
                .filter(|value| matches!(value, js::JsValue::String(id) if !id.is_empty()))
            {
                row = tables.sessions.get(owner);
            }
        }
        let session = row.map(js::to_serde).unwrap_or_default();
        let dir = if resolve_owner {
            session["dirId"].as_str()
        } else {
            did.as_deref()
        };
        let dir = dir
            .and_then(|id| tables.directories.get(&js::JsString::from(id)))
            .map(directory_list::directory_json)
            .unwrap_or_default();
        (session, dir)
    })
    .await
    .ok()
}

pub(super) async fn exists(value: &Value, name: &str) -> bool {
    match field(value, name).filter(|path| !path.is_empty()) {
        Some(path) => fs::metadata(path).await.is_ok_and(|m| m.is_dir()),
        None => false,
    }
}

async fn task(app: &App, id: &str) -> Result<(Value, Value), String> {
    let root = app.data_root.clone();
    let id = id.to_owned();
    let (row, dir_id) = tokio::task::spawn_blocking(move || {
        let state = tasks::read_board(&root)?;
        let row = state["tasks"][id.as_str()].clone();
        if !row.is_object() || truth(&row["mergedInto"]) || truth(&row["shellId"]) {
            return Ok::<_, String>((Value::Null, Value::Null));
        }
        let dir = board::dir(&state, &row);
        Ok((row, dir))
    })
    .await
    .map_err(|error| error.to_string())??;
    let dir_id = dir_id.as_str();
    let (_, dir) = snapshot(app, None, dir_id, false)
        .await
        .ok_or("could not read directories")?;
    Ok((row, dir))
}

pub(super) async fn base(dir: &Value) -> String {
    if let Some(base) = non_empty_field(dir, "baseBranch") {
        return base;
    }
    match field(dir, "path") {
        Some(path) => directory_list::base_branch(Path::new(path)).await,
        None => "main".into(),
    }
}

async fn active(app: &App, row: &Value) -> bool {
    let id = field(row, "id").unwrap_or_default();
    let live = crate::ws_chat_native::lifecycle::live(app, id).await;
    live["streaming"] == true || live["working"] == true || live["resident"] == true
}

async fn read_diff_file(root: &str, relative: &str) -> Option<Vec<u8>> {
    let path = Path::new(relative);
    if !path
        .components()
        .all(|part| matches!(part, Component::Normal(_)))
    {
        return None;
    }
    let root = fs::canonicalize(root).await.ok()?;
    let path = fs::canonicalize(root.join(path)).await.ok()?;
    if !path.starts_with(&root) || !fs::metadata(&path).await.ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .await
        .ok()?
        .take(512 * 1024 + 1)
        .read_to_end(&mut bytes)
        .await
        .ok()?;
    Some(bytes)
}

async fn target(app: &App, params: &Value) -> Option<(Value, Value)> {
    if let Some(id) = field(params, "taskId") {
        return task(app, id).await.ok();
    }
    snapshot(app, field(params, "sessionId"), None, true).await
}

async fn transaction(app: Arc<App>, params: Value) -> Result<Value, String> {
    let _task_guard = if params["taskId"].is_string() {
        Some(app.task_routes_write.lock().await)
    } else {
        None
    };
    let Some((row, dir)) = target(&app, &params).await else {
        return Err("could not read Git workspace".into());
    };
    if row.is_null() || dir.is_null() {
        return Ok(json!({"missing":true,"result":{"ok":false,"code":"task_not_found"}}));
    }
    let id = field(&row, "id").unwrap_or_default();
    let repo = Path::new(field(&dir, "path").ok_or("directory path missing")?);
    let tree = Path::new(field(&row, "worktreePath").ok_or("worktree path missing")?);
    let branch = field(&row, "branch").ok_or("worktree branch missing")?;
    let operation = field(&params, "op").unwrap_or_default();
    // The session owner serializes admission/lifecycle. Use the same ordering
    // as restore: lifecycle before the repository lock.
    let _lifecycle = app.native_chat.lock_lifecycle(id).await;
    if let Err(error) = app.native_chat.retire_idle_resident(&app, id).await {
        return Ok(json!({"result":{"ok":false,"blocked":true,"reasons":["busy"],"error":error}}));
    }
    let repo_lock = directory_list::repo_lock(repo).await;
    let permit = repo_lock.lock().await;
    // Record ownership may have changed while the request waited.
    let (current, current_dir) = target(&app, &params)
        .await
        .ok_or("could not refresh Git workspace")?;
    if current["id"] != row["id"]
        || current["worktreePath"] != row["worktreePath"]
        || current["branch"] != row["branch"]
        || current_dir["path"] != dir["path"]
        || current_dir["baseBranch"] != dir["baseBranch"]
    {
        return Ok(
            json!({"result":{"ok":false,"blocked":true,"reasons":["workspace-changed"],
            "error":"workspace changed while waiting for Git"}}),
        );
    }
    if params["taskId"].is_string() {
        let root = app.data_root.clone();
        let fenced = tokio::task::spawn_blocking(move || {
            let mut store = tasks::store(&root)?;
            tasks::mutation_fenced(&mut store, &current)
        })
        .await
        .map_err(|error| error.to_string())??;
        if fenced {
            return Ok(
                json!({"result":{"ok":false,"blocked":true,"reasons":["workspace-changed"],
                "error":"task workspace is being moved"}}),
            );
        }
    }
    let (_, sessions) = directory_list::record_snapshot(&app).await?;
    let mut live = false;
    let mut has_owner = false;
    for session in sessions
        .iter()
        .filter(|s| directory_list::same_worktree_path(&s["worktreePath"], &row["worktreePath"]))
    {
        has_owner = true;
        if active(&app, session).await {
            live = true;
            break;
        }
    }
    if live || (has_owner && operation == "task-cleanup") {
        return Ok(
            json!({"result":{"ok":false,"blocked":true,"reasons":["busy"],
            "error":"worktree is in use by a session"}}),
        );
    }
    let branch_base = base(&dir).await;
    let force = params["force"] == true;
    let result = if operation == "task-cleanup" {
        let task_id = field(&params, "taskId").ok_or("task id missing")?;
        if conflicting_task_owner(&app, task_id, &row["worktreePath"]).await? {
            return Ok(
                json!({"result":{"ok":false,"blocked":true,"reasons":["workspace-referenced"],
                "error":"worktree is referenced by another task"}}),
            );
        }
        let merged = if exists(&row, "worktreePath").await {
            let checkout = transactions::Checkout::open(repo, tree, &branch_base, branch).await?;
            let merged = checkout.merge().await?;
            if merged["ok"] != true {
                return Ok(
                    json!({"result":{"ok":false,"blocked":true,"code":"merge_failed","merge":merged}}),
                );
            }
            merged["merged"] == true
        } else {
            false
        };
        // The shared remover takes the same repository lease and checks the
        // registered branch again before removing it.
        drop(permit);
        match directory_list::remove_worktree_report(repo, tree, branch, &branch_base, force).await
        {
            Ok(mut result) => {
                result["merged"] = json!(merged);
                if let Err(error) = complete_task_cleanup(&app, task_id, &row).await {
                    result["ok"] = json!(false);
                    result["code"] = json!("workspace_record_cleanup_pending");
                    result["error"] = json!(error);
                }
                result
            }
            Err(error) if error.ends_with("refused: dirty") => json!({
                "ok":false,"blocked":true,"reasons":["dirty"],"error":error
            }),
            Err(error) if error.ends_with("refused: unmerged") => json!({
                "ok":false,"blocked":true,"reasons":["unmerged"],"error":error
            }),
            Err(error) => return Err(error),
        }
    } else {
        let checkout = transactions::Checkout::open(repo, tree, &branch_base, branch).await?;
        match operation {
            "session-merge" | "task-merge" => checkout.merge().await?,
            "session-sync" => checkout.sync(force).await?,
            "session-rebase" => checkout.resolve_rebase(params["action"] == "abort").await?,
            _ => return Err("unsupported Git operation".into()),
        }
    };
    app.session_merge.invalidate(id);
    app.git_push_states.invalidate(repo).await;
    if params["taskId"].is_null() && (result["ok"] == true || result["conflicts"].is_array()) {
        let merge_state = super::super::session_merge::probe(&dir, &row).await;
        app.session_merge.store(id, &merge_state);
        crate::ws_chat_native::lifecycle::publish(
            &app,
            id,
            json!({
                "type":"merge_status","sessionId":id,"mergeState":merge_state
            }),
        );
    }
    let _ = crate::app::air_routes::native::refresh_after_write(&app).await;
    Ok(json!({"result":result}))
}

async fn conflicting_task_owner(app: &App, id: &str, tree: &Value) -> Result<bool, String> {
    let root = app.data_root.clone();
    let id = id.to_owned();
    let tree = tree.to_owned();
    tokio::task::spawn_blocking(move || {
        let board = tasks::read_board(&root)?;
        Ok(board["tasks"].as_object().is_some_and(|rows| {
            rows.iter().any(|(key, row)| {
                key != &id && directory_list::same_worktree_path(&row["worktreePath"], &tree)
            })
        }))
    })
    .await
    .map_err(|error| error.to_string())?
}

async fn complete_task_cleanup(app: &App, id: &str, expected: &Value) -> Result<(), String> {
    let root = app.data_root.clone();
    let id = id.to_owned();
    let tree = expected["worktreePath"].clone();
    let branch = expected["branch"].clone();
    tokio::task::spawn_blocking(move || {
        let mut board = tasks::read_board(&root)?;
        let row = &mut board["tasks"][id.as_str()];
        if row.is_null() || (row["worktreePath"].is_null() && row["branch"].is_null()) {
            return Ok(());
        }
        if row["worktreePath"] != tree || row["branch"] != branch {
            return Err("task workspace changed before cleanup was recorded".into());
        }
        row["worktreePath"] = Value::Null;
        row["branch"] = Value::Null;
        tasks::persist(&root, &mut board)
    })
    .await
    .map_err(|error| error.to_string())?
}

pub(super) async fn call(app: &Arc<App>, params: Value) -> Option<Value> {
    let op = field(&params, "op")?;
    let sid = field(&params, "sessionId");
    let did = field(&params, "dirId");
    let tid = field(&params, "taskId");
    Some(match op {
        "git" => {
            let args = params["args"]
                .as_array()?
                .iter()
                .map(Value::as_str)
                .collect::<Option<Vec<_>>>()?;
            transactions::git(
                Path::new(field(&params, "repo")?),
                &args,
                params["maxBuffer"].as_u64()? as usize,
                params["raw"] == true,
            )
            .await
        }
        "base-branch" => {
            json!({"ok":true,"baseBranch":base(&json!({"path":params["dirPath"]})).await})
        }
        "lookup" => {
            let (row, dir) = snapshot(app, sid, did, false).await?;
            json!({"session":row,"dir":dir,
                "sessionWorktreeExists":exists(&row, "worktreePath").await,"dirPathExists":exists(&dir, "path").await})
        }
        "session" => {
            let (row, dir) = snapshot(app, sid, None, true).await?;
            if row.is_null() {
                json!({"error":"session not found"})
            } else if dir.is_null() {
                json!({"error":"directory not found"})
            } else {
                json!({"session":row,"dir":dir,"worktreeExists":exists(&row, "worktreePath").await})
            }
        }
        "merge-state" => {
            let (row, dir) = target(app, &params).await?;
            let single_session_view =
                params["priority"] == true && params["taskId"].is_null() && sid.is_some();
            let value = if row.is_null() {
                json!({"mergeReady":false,"dirty":false,"ahead":0,"reason":"no-worktree"})
            } else if params["refresh"] == true {
                let next = super::super::session_merge::probe(&dir, &row).await;
                if let Some(id) = field(&row, "id") {
                    app.session_merge.store(id, &next);
                }
                if single_session_view
                    && super::auto_sync::is_auto_sync_enabled(&row)
                    && super::auto_sync::should_trigger_background_ff(&next)
                {
                    if let Some(session_id) = sid {
                        super::auto_sync::spawn_background_ff_only(
                            Arc::clone(app),
                            session_id.to_owned(),
                        );
                    }
                }
                next
            } else if single_session_view {
                let session_id = sid.unwrap_or_default().to_owned();
                let auto_sync_on = super::auto_sync::is_auto_sync_enabled(&row);
                let app_for_probe = Arc::clone(app);
                let sid_for_probe = session_id.clone();
                let cached = app.session_merge.get_and_then(&row, &dir, move |probed| {
                    if auto_sync_on && super::auto_sync::should_trigger_background_ff(&probed) {
                        super::auto_sync::spawn_background_ff_only(app_for_probe, sid_for_probe);
                    }
                });
                if auto_sync_on && super::auto_sync::should_trigger_background_ff(&cached) {
                    super::auto_sync::spawn_background_ff_only(Arc::clone(app), session_id);
                }
                cached
            } else {
                app.session_merge.get(&row, &dir)
            };
            json!({"ok":true,"value":value})
        }
        "sync-gate-facts" => {
            let (row, _) = snapshot(app, sid, None, true).await?;
            json!({"active":active(app, &row).await,"classifyState":row["taskState"]["classifyState"]})
        }
        "task-worktree" => {
            let (row, dir) = task(app, tid?).await.ok()?;
            if dir.is_null() {
                json!({"info":null})
            } else {
                json!({"info":{"worktreePath": row["worktreePath"],"branch":row["branch"],"dir":dir},
                    "worktreeExists":exists(&row, "worktreePath").await})
            }
        }
        "read-text" => {
            let root = field(&params, "worktree")?;
            let path = field(&params, "path")?;
            match read_diff_file(root, path).await {
                Some(bytes) if !session_git::is_probably_binary(&bytes) => {
                    json!({"exists":true,"binary":false,"text":String::from_utf8_lossy(&bytes)})
                }
                Some(_) => json!({"exists":true,"binary":true,"text":""}),
                None => json!({"exists":false,"binary":false,"text":""}),
            }
        }
        "read-facts" => {
            let root = field(&params, "worktree")?;
            let mut facts = Vec::new();
            for path in params["paths"]
                .as_array()?
                .iter()
                .filter_map(Value::as_str)
                .take(session_git::FILE_CAP)
            {
                if let Some(bytes) = read_diff_file(root, path).await {
                    let binary = session_git::is_probably_binary(&bytes);
                    let additions = if binary {
                        0
                    } else {
                        session_git::count_text_lines(&String::from_utf8_lossy(&bytes))
                    };
                    facts.push(json!({"path":path,"binary":binary,"additions":additions}));
                }
            }
            json!({"facts":facts})
        }
        "session-merge" | "session-sync" | "session-rebase" | "task-merge" | "task-cleanup" => {
            // An HTTP cancellation cannot interrupt publication or rollback.
            let app = app.clone();
            match tokio::spawn(transaction(app, params)).await {
                Ok(Ok(answer)) => answer,
                Ok(Err(error)) => json!({"error":{"code":"git_operation_failed","message":error}}),
                Err(error) => {
                    json!({"error":{"code":"git_operation_failed","message":error.to_string()}})
                }
            }
        }
        _ => return None,
    })
}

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
    super::air_workspace::restore(app, target).await?;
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
        let title = spec["title"].as_str().ok_or("title required")?;
        let selected_cli = spec
            .get("cli")
            .cloned()
            .or_else(|| source.get("cli").map(js::to_serde));
        let target_is_codex = matches!(
            selected_cli.as_ref().and_then(Value::as_str),
            Some("codex" | "codex-exp")
        );
        // Codex uses a separate provider catalog and model defaults.
        let inherit_runtime = !target_is_codex || store::is_codex(source);
        let mut runtime = serde_json::Map::new();
        if let Some(value) = selected_cli {
            runtime.insert("cli".into(), value);
        }
        for key in ["model", "provider", "providerSelection", "effort", "agent"] {
            let inherited = if inherit_runtime {
                source.get(key)
            } else {
                None
            };
            if let Some(value) = spec
                .get(key)
                .cloned()
                .or_else(|| inherited.map(js::to_serde))
            {
                runtime.insert(key.into(), value);
            }
        }
        let runtime = Value::Object(runtime);
        if !shell::supported_cli(&js::from_serde(&runtime)) {
            return Err("target_execution_unavailable".into());
        }
        let mut tasks = shell::task_store(&root)?;
        let (key, task) =
            tasks.reserve_standalone_task(&directory["id"], &client, title, runtime)?;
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
        tasks.complete_schedule_task(&key, &js::to_serde(record), &directory)?;
        Ok(json!({"chatId":execution,"taskId":task["id"],"label":title}))
    })
    .await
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
        super::air_workspace::restore(app, id).await?;
        let session = app.native_chat.session(app, id).await?;
        let busy = {
            let state = session.lock().await;
            state.active.is_some() || state.shell_worker
        };
        if busy {
            super::question_delivery::queue_changed(app, id).await;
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
        if let Some(cancel) = current.active.as_mut().and_then(super::Active::take_cancel) {
            let _ = cancel.send(());
        }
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

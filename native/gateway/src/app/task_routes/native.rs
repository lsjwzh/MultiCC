use super::super::App;

pub(super) mod deletion;
use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, TimeZone, Utc};
pub(crate) use deletion::{ensure_task_slot, inactive_capacity_ids};
use multicc_core::{
    js::{self, string::js_trim},
    orchestration_store,
    random_id::random_uuid_v4,
    task_domain::{
        board,
        host::{Dates, Facts, Order},
        normalize, num, planning, repository, text, truth, view,
    },
    task_state_reconcile,
    task_store::TaskStore,
};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

pub(crate) fn now() -> i64 {
    Utc::now().timestamp_millis()
}

pub(crate) fn records(app: &App) -> Result<(Vec<Value>, Vec<Value>), String> {
    app.session_records()?.read(|tables| {
        (
            tables.sessions.values().map(js::to_serde).collect(),
            tables.directories.values().map(js::to_serde).collect(),
        )
    })
}

pub(crate) fn reconcile_records_with_orchestration(root: &Path, records: &mut [Value]) {
    let schedule_truths =
        orchestration_store::all_session_schedule_truths(&root.join("orchestration.sqlite"))
            .map(|(_, map)| map)
            .unwrap_or_default();
    for record in records.iter_mut() {
        let Some(id) = record["id"].as_str() else {
            continue;
        };
        let reconciled = task_state_reconcile::reconcile_task_state(
            record.get("taskState"),
            schedule_truths.get(id),
            None,
            false,
            None,
        );
        if !reconciled.is_null() {
            record["taskState"] = reconciled;
            let (next_run_state, _) = task_state_reconcile::reconciled_run_state_fact(
                &record["taskState"],
                record["runState"].as_str(),
            );
            if let Some(next_run_state) = next_run_state {
                if record["runState"].as_str() != Some(next_run_state.as_str()) {
                    record["runState"] = Value::String(next_run_state);
                }
            }
        }
    }
}

pub(crate) async fn busy_sessions(app: &App) -> Result<HashSet<String>, String> {
    use crate::ws_chat_native::lifecycle;
    use futures_util::{stream, StreamExt};
    let owner = app.session_records()?;
    let ids: Vec<String> = tokio::task::spawn_blocking(move || {
        owner.read(|tables| {
            tables
                .sessions
                .values()
                .filter_map(|record| match record.get("id") {
                    Some(js::JsValue::String(id)) => Some(id.to_string_lossy()),
                    _ => None,
                })
                .collect()
        })
    })
    .await
    .map_err(|err| err.to_string())??;
    Ok(stream::iter(ids)
        .map(|id| async move {
            let state = lifecycle::live(app, &id).await;
            (state["streaming"] == true || state["working"] == true).then_some(id)
        })
        .buffer_unordered(32)
        .filter_map(std::future::ready)
        .collect()
        .await)
}

pub(crate) fn store_file(root: &Path) -> PathBuf {
    root.join("task-shells.sqlite")
}

pub(crate) fn store(root: &Path) -> Result<TaskStore, String> {
    let path = store_file(root);
    TaskStore::open(path.to_str().ok_or("invalid task store path")?)
}

pub(crate) fn store_call(store: &mut TaskStore, command: Value) -> Result<Value, String> {
    let result = store.run(&command.to_string())?;
    multicc_core::json_lenient::from_str(&result).map_err(|error| error.to_string())
}

pub(crate) fn read_board(root: &Path) -> Result<Value, String> {
    let raw = repository::read_board_snapshot(&root.join("task_board.json"))?;
    let mut board = raw;
    if num(&board["schemaVersion"]) < 2.0 {
        let facts = board_facts(&board, &Value::Null);
        board = normalize::normalize(&board, facts.host());
    }
    Ok(board)
}

fn wire_date(value: &Value) -> Value {
    let ms = if let Some(number) = value.as_f64() {
        Some(number)
    } else if let Some(flag) = value.as_bool() {
        Some(if flag { 1.0 } else { 0.0 })
    } else {
        let value = js_trim(text(value));
        DateTime::parse_from_rfc3339(value)
            .ok()
            .map(|at| at.timestamp_millis() as f64)
            .or_else(|| {
                let at = NaiveDate::parse_from_str(value, "%Y-%m-%d").ok()?;
                Some(at.and_hms_opt(0, 0, 0)?.and_utc().timestamp_millis() as f64)
            })
            .or_else(|| {
                [
                    "%Y-%m-%dT%H:%M:%S%.f",
                    "%Y-%m-%dT%H:%M",
                    "%Y-%m-%d %H:%M:%S%.f",
                ]
                .iter()
                .find_map(|format| NaiveDateTime::parse_from_str(value, format).ok())
                .and_then(|at| Local.from_local_datetime(&at).earliest())
                .map(|at| at.timestamp_millis() as f64)
            })
    };
    ms.and_then(js::json::date_to_iso_string)
        .map_or(Value::Null, Value::String)
}

fn board_facts(board: &Value, due: &Value) -> Facts {
    let dates = board["tasks"]
        .as_object()
        .into_iter()
        .flat_map(|tasks| tasks.values().map(|task| &task["dueAt"]))
        .chain(std::iter::once(due))
        .filter(|value| !value.is_null())
        .map(|value| json!([value, wire_date(value)]))
        .collect::<Vec<_>>();
    Facts {
        order: Order::for_board(board),
        dates: Dates::from_pairs(&json!(dates)),
    }
}

// Gateway does not own a separate task board. The repository enforces the
// same revision check for concurrent chat, cron, and HTTP writers.
pub(crate) fn persist(root: &Path, board: &mut Value) -> Result<(), String> {
    let file = root.join("task_board.json");
    let expected = num(&board["revision"]);
    if !(0.0..9_007_199_254_740_991.0).contains(&expected) || expected.fract() != 0.0 {
        return Err("invalid task board revision".into());
    }
    let previous = std::mem::replace(&mut board["revision"], json!(expected + 1.0));
    match repository::save_board(&file, board, Some(&json!(expected)), false) {
        Ok(_) => Ok(()),
        Err(error) => {
            board["revision"] = previous;
            Err(error)
        }
    }
}

fn reply(status: u16, body: Value) -> Value {
    json!({"reply":{"status":status,"body":body}})
}

fn reject(status: u16, error: &str) -> Value {
    reply(status, json!({"error":error}))
}

pub(crate) fn mutation_fenced(store: &mut TaskStore, task: &Value) -> Result<bool, String> {
    if !store_call(
        store,
        json!({"op":"get","kind":"task:relocation","id":task["id"]}),
    )?
    .is_null()
    {
        return Ok(true);
    }
    for session in [&task["chatSessionId"], &task["sessionId"]]
        .into_iter()
        .filter_map(Value::as_str)
    {
        if !store_call(
            store,
            json!({"op":"get","kind":"task-employee:session-fence","id":session}),
        )?
        .is_null()
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn planning_request(
    app: &App,
    request: &Value,
    live: &HashSet<String>,
) -> Result<Value, String> {
    let root = &app.data_root;
    let mut state = read_board(root)?;
    let (mut records, directories) = records(app)?;
    let mut body = request["body"]
        .as_object()
        .cloned()
        .map_or_else(|| json!({}), Value::Object);
    let op = text(&request["op"]);
    let creating = op == "planning-create";
    let renaming = op == "planning-rename";
    let task = board::resolve(&state, text(&request["taskId"]));
    if !creating && task.is_null() {
        return Ok(reject(404, "task_not_found"));
    }
    if !creating && mutation_fenced(&mut store(root)?, &task)? {
        return Ok(reject(409, "task_busy"));
    }
    let source = js_trim(text(&body["sourceTaskId"]));
    if creating && !source.is_empty() {
        let original = board::resolve(&state, source);
        if original.is_null() {
            return Ok(json!({"outcome": {"ok":false,"error":"task_not_found"}}));
        }
        if original["status"] == "archived" || truth(&original["deleting"]) {
            return Ok(json!({"outcome": {"ok":false,"error":"task_archived"}}));
        }
        let mut defaults = json!({
            "title":original["title"],
            "description":original.get("description").filter(|v| truth(v)).unwrap_or(&original["title"]),
            "dirId":board::dir(&state,&original),
            "priority":original["priority"],
            "dueAt":original["dueAt"],
            "acceptanceCriteria":text(&original["acceptanceCriteria"]),
        });
        defaults
            .as_object_mut()
            .unwrap()
            .extend(body.as_object().unwrap().clone());
        body = defaults;
    }
    let dir_id = js_trim(text(&body["dirId"]));
    if ((creating && !dir_id.is_empty())
        || (op == "planning-update" && body.get("dirId").is_some()))
        && !directories.iter().any(|dir| dir["id"] == dir_id)
    {
        return Ok(reject(409, "directory_not_found"));
    }

    let action = match op {
        "planning-create" => "createPlannedTask",
        "planning-rename" => "renameTask",
        "planning-move" => "movePlannedTask",
        _ => "updatePlannedTask",
    };
    let id = if creating {
        format!("tsk-plan-{}", random_uuid_v4().map_err(|e| e.to_string())?)
    } else {
        text(&task["id"]).to_owned()
    };
    let at = now();
    let command = json!({
        "action":action,"taskId":id,"input":if renaming { &body["title"] } else { &body },
        "options":{"now":at,"expectedRevision":body.get("expectedRevision").filter(|v| !v.is_null()).unwrap_or(&body["revision"])},
    });
    let facts = board_facts(&state, &body["dueAt"]);
    let result = planning::apply(&mut state, &command, facts.host())?;
    let outcome = &result["result"];
    if outcome["ok"] != true {
        return Ok(json!({"outcome":outcome}));
    }
    if !creating && !renaming && body["workflowStage"] == "done" && task["workflowStage"] != "done"
    {
        if let Some(conflict) = busy_queue(
            root,
            &task,
            live,
            "当前任务仍在执行；请先取消，或等待其进入冻结状态后再移动到已完成。",
        )? {
            return Ok(conflict);
        }
    }
    let committed = &outcome["task"];
    reconcile_records_with_orchestration(root, &mut records);
    let dto = task_dto(&state, committed, &records, facts.host());
    match persist(root, &mut state) {
        Ok(()) => {}
        Err(reason) if reason == "TASK_BOARD_REVISION_CONFLICT" => {
            return Ok(json!({"outcome":{"ok":false,"error":"revision_conflict"}}));
        }
        Err(reason) => return Err(reason),
    }
    let title_changed =
        renaming || (op == "planning-update" && committed["title"] != task["title"]);
    Ok(
        json!({"task":dto,"revision":state["revision"],"renamed":title_changed.then(|| committed.clone())}),
    )
}

pub(crate) fn task_dto(
    state: &Value,
    task: &Value,
    records: &[Value],
    host: multicc_core::task_domain::host::Host<'_>,
) -> Value {
    let id = text(&task["id"]);
    let mut tasks = serde_json::Map::new();
    tasks.insert(id.into(), task.clone());
    let single = json!({"tasks":tasks,"modules":state["modules"],"taskGroups":state["taskGroups"]});
    let facts = records
        .iter()
        .filter_map(|r| {
            r["id"].as_str().map(|id| {
                let (reconciled_state, run_state_at) =
                    task_state_reconcile::reconciled_run_state_fact(
                        &r["taskState"],
                        r["runState"].as_str(),
                    );
                let run_state = reconciled_state
                    .map(Value::String)
                    .unwrap_or_else(|| r["runState"].clone());
                let mut fact = serde_json::Map::with_capacity(3);
                fact.insert("hasTurn".to_owned(), json!(board::session_has_turn(r)));
                fact.insert("runState".to_owned(), run_state);
                if let Some(at) = run_state_at {
                    fact.insert("runStateAt".to_owned(), json!(at));
                }
                (id.to_owned(), Value::Object(fact))
            })
        })
        .collect::<serde_json::Map<_, _>>();
    let mut dto = view::apply(
        &single,
        &json!({"facts":facts,"now":now(),"hasTurnPort":true,"hasRunPort":true}),
        host,
    )["tasks"][0]
        .clone();
    dto["mergedTaskCount"] = json!(multicc_core::task_domain::objects(&state["tasks"])
        .filter(|candidate| truth(&candidate["mergedInto"])
            && board::resolve(state, text(&candidate["id"]))["id"] == task["id"])
        .count());
    let session = |id: &Value| {
        records
            .iter()
            .find(|record| !id.is_null() && record["id"] == *id)
    };
    if let Some(ids) = dto["sessionIds"].as_array_mut() {
        ids.retain(|id| session(id).is_none_or(|record| record["taskExecutionSlot"] != true));
    }
    if let Some(route) = dto["routing"].as_object_mut() {
        let target = route.get("targetSessionId").cloned().unwrap_or(Value::Null);
        let label = session(&target)
            .and_then(|record| record.get("label"))
            .filter(|label| truth(label))
            .cloned()
            .unwrap_or(target);
        route.insert("targetLabel".into(), label);
        if let Some(worker) = route.get("workerSessionId").filter(|id| truth(id)).cloned() {
            if session(&worker).is_some_and(|record| record["taskExecutionSlot"] == true) {
                route.shift_remove("workerSessionId");
                route.insert("internalExecution".into(), json!(true));
            } else {
                let label = session(&worker)
                    .and_then(|record| record.get("label"))
                    .filter(|label| truth(label))
                    .cloned()
                    .unwrap_or(worker);
                route.insert("workerLabel".into(), label);
            }
        }
    }
    let bound = records
        .iter()
        .find(|r| r["id"] == task["chatSessionId"] && !r["id"].is_null());
    dto["workspaceState"] = match bound {
        Some(r)
            if matches!(
                text(&r["workspaceState"]),
                "hibernated" | "hibernating" | "thawing"
            ) =>
        {
            json!("hibernated")
        }
        Some(_) => json!("awake"),
        None => Value::Null,
    };
    dto["lastWorkAt"] = bound
        .and_then(|r| {
            r.get("lastWorkAt")
                .filter(|v| truth(v))
                .or_else(|| r.get("createdAt"))
        })
        .cloned()
        .unwrap_or(Value::Null);
    dto["hibernatedAt"] = bound.map_or(Value::Null, |r| r["hibernatedAt"].clone());
    dto
}

fn busy_queue(
    root: &Path,
    task: &Value,
    live: &HashSet<String>,
    note: &str,
) -> Result<Option<Value>, String> {
    let file = root.join("orchestration.sqlite");
    let ids = if truth(&task["routing"]["workerSessionId"]) {
        vec![task["routing"]["workerSessionId"].clone()]
    } else {
        board::run_ids(task)
    };
    for id in ids
        .into_iter()
        .filter_map(|id| id.as_str().map(str::to_owned))
    {
        let snapshot = js::to_serde(&orchestration_store::chat_queue_snapshot(&file, &id)?);
        let active = &snapshot["active"];
        if live.contains(&id)
            || (active["taskId"] == task["id"]
                && !active["taskId"].is_null()
                && snapshot["state"] != "frozen")
        {
            return Ok(Some(reply(
                409,
                json!({
                    "error":"task_busy",
                    "note":note
                }),
            )));
        }
    }
    Ok(None)
}

pub(super) fn graph(app: &App, dir: &str) -> Result<Value, String> {
    let board = read_board(&app.data_root)?;
    let (mut records, directories) = records(app)?;
    reconcile_records_with_orchestration(&app.data_root, &mut records);
    let mut store = store(&app.data_root)?;
    let mut graph = json!({});
    for (key, kind) in [
        ("tasks", "task"),
        ("shells", "shell"),
        ("links", "link"),
        ("relations", "relation"),
    ] {
        graph[key] = store_call(&mut store, json!({"op":"list","kind":kind}))?;
    }
    Ok(multicc_core::task_domain::graph::build(
        &board,
        &graph,
        &records,
        &directories,
        dir,
    ))
}

pub(crate) async fn sync_title(app: &App, task: &Value) -> Result<(), String> {
    let task_id = text(&task["id"]).trim().to_owned();
    let title = text(&task["title"]).trim().to_owned();
    if task_id.is_empty() || title.is_empty() {
        return Ok(());
    }
    sync_title_inner(app, &task_id, &title, true, None, None).await
}

pub(crate) async fn sync_auto_title(
    app: &App,
    task_id: &str,
    new_title: &str,
    prev_title: Option<&str>,
    raw_user_prompt: Option<&str>,
) -> Result<(), String> {
    let task_id = task_id.trim();
    let new_title = new_title.trim();
    if task_id.is_empty() || new_title.is_empty() {
        return Ok(());
    }
    sync_title_inner(app, task_id, new_title, false, prev_title, raw_user_prompt).await
}

async fn sync_title_inner(
    app: &App,
    task_id: &str,
    title: &str,
    force_session_label: bool,
    prev_title: Option<&str>,
    raw_user_prompt: Option<&str>,
) -> Result<(), String> {
    use crate::ws_chat_native::lifecycle;

    let sqlite_path = store_file(&app.data_root);
    let tid_sqlite = task_id.to_owned();
    let title_sqlite = title.to_owned();
    tokio::task::spawn_blocking(move || {
        TaskStore::sync_task_title_in_file(&sqlite_path, &tid_sqlite, &title_sqlite)
    })
    .await
    .map_err(|err| err.to_string())??;

    let owner = app.session_records()?;
    let task_id_val = json!(task_id);
    let sessions = tokio::task::spawn_blocking(move || {
        owner.read(|tables| {
            tables
                .sessions
                .values()
                .filter_map(|row| {
                    if row.get("taskBoundTaskId").map(js::to_serde).as_ref() != Some(&task_id_val) {
                        return None;
                    }
                    row.get("id")
                        .map(|id| js::js_to_string(id).to_string_lossy())
                })
                .collect::<Vec<_>>()
        })
    })
    .await
    .map_err(|err| err.to_string())??;

    for session in sessions {
        let next_title = title.to_owned();
        let tid = task_id.to_owned();
        let prev = prev_title.map(str::to_owned);
        let raw_prompt = raw_user_prompt.map(str::to_owned);
        let changed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let changed_flag = changed.clone();
        let updated = lifecycle::change_record(app, &session, move |record, _| {
            if record["taskBoundTaskId"].as_str() != Some(tid.as_str()) {
                return Ok(());
            }
            let allow = if force_session_label {
                record["label"].as_str() != Some(next_title.as_str())
            } else {
                multicc_core::task_domain::classification::should_rewrite_session_label(
                    record,
                    &tid,
                    &next_title,
                    prev.as_deref(),
                    raw_prompt.as_deref(),
                )
            };
            if allow {
                record["label"] = json!(next_title);
                changed_flag.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            Ok(())
        })
        .await?;
        if changed.load(std::sync::atomic::Ordering::SeqCst) {
            let event = json!({
                "type": "session_updated",
                "sessionId": session,
                "label": title,
            });
            lifecycle::publish(app, &session, event.clone());
            if let Some(dir) = updated["dirId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
            {
                let workspace = app.workspace_stream.clone();
                let root = app.data_root.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    super::super::workspace_stream::append(&workspace, &root, &dir, event)
                })
                .await;
            }
        }
    }
    Ok(())
}

pub(super) async fn mark_achieved(
    app: &std::sync::Arc<App>,
    task_id: &str,
) -> Result<Value, String> {
    use crate::ws_chat_native::lifecycle;
    use multicc_core::task_routes::{mark_achieved_ok, mark_achieved_refusal, MarkFacts};
    let mut facts = MarkFacts::default();
    let owner = app.session_records()?;
    let task = task_id.to_owned();
    let target = tokio::task::spawn_blocking(move || {
        owner.read(|tables| {
            let mut legacy = None;
            for row in tables.sessions.values().map(js::to_serde) {
                if row["kind"] != "chat" || matches!(text(&row["type"]), "aux" | "gateway") {
                    continue;
                }
                if row["taskBoundTaskId"] == task {
                    return Some(row);
                }
                if legacy.is_none() && row["taskState"]["taskId"] == task {
                    legacy = Some(row);
                }
            }
            legacy
        })
    })
    .await
    .map_err(|err| err.to_string())??;
    if let Some(row) = target {
        facts.found = true;
        facts.session_id = text(&row["id"]).to_owned();
        let state = lifecycle::task_state(app, &facts.session_id).await?;
        facts.goal_state = text(&state["goalState"]).to_owned();
        facts.classify_state = text(&state["classifyState"]).to_owned();
        facts.streaming = lifecycle::live(app, &facts.session_id).await["streaming"] == true;
    }
    if let Some((status, body)) = mark_achieved_refusal(&facts) {
        return Ok(reply(status, body));
    }
    let session = facts.session_id;
    if let Err(error) =
        lifecycle::patch_task_state(app, &session, "set-goal-achieved", &Value::Null).await
    {
        if error != "session is still active" {
            return Err(error);
        }
        return Ok(reply(
            409,
            multicc_core::task_routes::mark_achieved_failure(
                409,
                "task_streaming",
                "任务正在执行，无法标记达成目标",
            ),
        ));
    }
    lifecycle::publish(
        app,
        &session,
        json!({"type":"task_state","taskId":task_id,
        "sessionId":session,"goalState":"achieved"}),
    );
    Ok(mark_achieved_ok(task_id))
}

pub(super) fn status(app: &App, request: &Value, live: &HashSet<String>) -> Result<Value, String> {
    let root = &app.data_root;
    let mut state = read_board(root)?;
    let mut task = board::resolve(&state, text(&request["taskId"]));
    if task.is_null() {
        return Ok(reject(404, "task_not_found"));
    }
    if truth(&task["deleting"]) {
        return Ok(reject(409, "task_deleting"));
    }
    let desired = text(&request["body"]["status"]);
    if task["status"] == "archived" && desired == "done" {
        return Ok(reject(409, "task_archived"));
    }
    let id = text(&task["id"]).to_owned();
    let (mut records, _) = records(app)?;
    let mut db = store(root)?;
    if mutation_fenced(&mut db, &task)? {
        return Ok(reject(409, "task_busy"));
    }
    let shell = store_call(&mut db, json!({"op":"get","kind":"task","id":id}))?;
    if !shell.is_null() && desired != "archived" && task["status"] != "archived" {
        if shell["embedded"] == true {
            return Ok(reject(409, "task_board_read_only"));
        }
        if !task["chatSessionId"].is_null() {
            return Ok(reject(409, "task_shell_route_required"));
        }
    }
    let facts = board_facts(&state, &Value::Null);
    let requested_revision = request["body"]
        .get("expectedRevision")
        .filter(|revision| !revision.is_null())
        .unwrap_or(&request["body"]["revision"]);
    let revision = if task["recordType"] == "planned" {
        planning::apply(
            &mut state,
            &json!({"action":"planningRevision","input":task["planningRevision"]}),
            facts.host(),
        )?["result"]
            .clone()
    } else {
        Value::Null
    };
    if !revision.is_null() && !requested_revision.is_null() {
        let validated = planning::apply(
            &mut state,
            &json!({"action":"validateExpectedRevision",
            "task":task,"input":requested_revision}),
            facts.host(),
        )?["result"]
            .clone();
        if validated["ok"] != true {
            return Ok(reply(
                multicc_core::task_routes::planning_status(text(&validated["error"])),
                validated,
            ));
        }
    }
    if desired != "active" {
        if let Some(conflict) = busy_queue(
            root,
            &task,
            live,
            "当前任务仍在执行；请先取消，或等待其进入冻结状态后再明确标记完成。",
        )? {
            return Ok(conflict);
        }
    }
    let at = json!(now());
    if desired == "archived" || task["status"] == "archived" {
        let operation = if desired == "archived" {
            "archive"
        } else {
            "restore"
        };
        board::apply(
            &mut state,
            &json!({"action":"lifecycle","operation":operation,"taskId":id,"now":at}),
        )?;
    } else {
        task["status"] = json!(desired);
        task["updatedAt"] = at.clone();
        if !planning::align_stage(&mut task, &json!(desired), &at, &state) && !revision.is_null() {
            task["planningRevision"] = json!(num(&revision) + 1.);
        }
        state["tasks"][&id] = task;
    }
    reconcile_records_with_orchestration(root, &mut records);
    let dto = task_dto(&state, &state["tasks"][&id], &records, facts.host());
    if let Err(error) = persist(root, &mut state) {
        if error == "TASK_BOARD_REVISION_CONFLICT" {
            return Ok(reject(409, "revision_conflict"));
        }
        return Err(error);
    }
    Ok(
        json!({"ok":true,"releasedSession":false,"releasedSessions":0,"task":dto,"revision":state["revision"]}),
    )
}

/// A task without a checkout or registry owner changes project in one board
/// revision. Bound task relocation is owned by the session/worktree migration.
pub(super) fn relocate_board(
    app: &App,
    request: &Value,
    live: &HashSet<String>,
) -> Result<Option<Value>, String> {
    let root = &app.data_root;
    let mut state = read_board(root)?;
    let mut task = board::resolve(&state, text(&request["taskId"]));
    let reject = |status, code| Some(reply(status, json!({"ok":false,"error":code})));
    if task.is_null() {
        return Ok(reject(404, "task_not_found"));
    }
    if truth(&task["deleting"]) {
        return Ok(reject(409, "task_deleting"));
    }
    if task["status"] == "archived" {
        return Ok(reject(409, "task_archived"));
    }
    if busy_queue(root, &task, live, "当前任务仍在执行")?.is_some() {
        return Ok(reject(409, "task_busy"));
    }
    let dir = js_trim(text(&request["body"]["dirId"]));
    if dir.is_empty() {
        return Ok(reject(400, "dirId required"));
    }
    let (mut records, dirs) = records(app)?;
    let Some(target) = dirs.iter().find(|d| d["id"] == dir) else {
        return Ok(reject(404, "target directory not found"));
    };
    let id = text(&task["id"]).to_owned();
    let mut store = store(root)?;
    let pending = store_call(
        &mut store,
        json!({"op":"get","kind":"task:relocation","id":id}),
    )?;
    if !pending.is_null() {
        return Ok(None);
    }
    reconcile_records_with_orchestration(root, &mut records);
    let facts = board_facts(&state, &Value::Null);
    if board::dir(&state, &task) == dir {
        return Ok(Some(
            json!({"ok":true,"unchanged":true,"task":task_dto(&state,&task,&records,facts.host())}),
        ));
    }
    let indexed = store_call(&mut store, json!({"op":"get","kind":"task","id":id}))?;
    if !indexed.is_null() || truth(&task["worktreePath"]) || truth(&task["chatSessionId"]) {
        return Ok(None);
    }
    task["dirId"] = json!(dir);
    if truth(&task["moduleId"]) {
        task["moduleId"] = Value::Null;
    }
    if let Some(refs) = task["refs"].as_array_mut() {
        for reference in refs {
            if truth(&reference["dirId"])
                && records
                    .iter()
                    .any(|r| r["id"] == reference["sessionId"] && r["dirId"] == dir)
            {
                reference["dirId"] = json!(dir);
            }
        }
    }
    task["updatedAt"] = json!(now());
    state["tasks"][&id] = task;
    persist(root, &mut state)?;
    Ok(Some(
        json!({"ok":true,"task":task_dto(&state,&state["tasks"][&id],&records,facts.host()),
        "dirId":dir,"cwd":target["path"],"carried":null,"planned":true}),
    ))
}

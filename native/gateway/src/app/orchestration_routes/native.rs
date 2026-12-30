//! Standalone HTTP and turn-scoped Router adapters for the durable scheduler.
use std::sync::Arc;
use std::time::Duration;

use axum::http::StatusCode;
use multicc_core::{js::js_trim, orchestration_store::is_terminal_task_status, random_id};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::{
    scheduler::{blocking, now, Scheduler},
    Route,
};
use crate::app::App;
use crate::router_tools::{
    self, Call, Dispatch, DispatchMode, Error, Progress, Receipt, ReceiptAction, Target, Turn,
};
use crate::ws_chat_native::orchestration as chat;

fn hash(parts: &[&str]) -> String {
    format!("{:x}", Sha256::digest(parts.join("\0").as_bytes()))
}

fn internal(detail: String) -> Error {
    eprintln!("[multicc-gateway] orchestration request failed: {detail}");
    Error::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        "orchestration_failed",
        "orchestration request failed",
    )
}

fn conflict(code: &str) -> Error {
    Error::new(StatusCode::CONFLICT, code, code)
}

fn target_error(code: String) -> Error {
    match code.as_str() {
        "target_task_terminal" | "target_execution_unavailable" | "idempotency_conflict" => {
            conflict(&code)
        }
        "target_not_found"
        | "target_task_not_found"
        | "target_directory_not_found"
        | "employee_not_found"
        | "source_session_missing" => Error::new(StatusCode::NOT_FOUND, &code, &code),
        // A `new_task.provider_selection` naming a preset this machine does
        // not have is the caller's mistake, not a server fault.
        "provider_selection_not_found" | "employee_archived" | "invalid_employee_id" => {
            Error::new(StatusCode::BAD_REQUEST, &code, &code)
        }
        _ => internal(code),
    }
}

fn terminal(op: &Value) -> bool {
    op["status"].as_str().is_some_and(is_terminal_task_status)
}

fn result_value(value: Value) -> Result<Value, String> {
    if let Some(result) = value["resultJson"].as_str() {
        multicc_core::json_lenient::from_str(result).map_err(|error| error.to_string())
    } else if value["result"].is_object() {
        Ok(value["result"].clone())
    } else {
        Ok(value)
    }
}

pub(crate) fn admission(
    scheduler: &Scheduler,
    owner: &str,
    id: &str,
    key: &str,
    spec: Value,
    timer: Option<&str>,
) -> Result<Value, String> {
    scheduler.with(|db| {
        let mut input = json!({
            "id":id,"idValueJson":json!(id).to_string(),"kind":"dispatch",
            "ownerValueJson":json!(owner).to_string(),
            "resultValueJson":if spec["resultMode"] == "async" { json!(owner).to_string() } else { "null".into() },
            "specJson":spec.to_string(),"idempotencyKey":key,"timerId":timer,
        });
        for attempt in 0..=4 {
            input["expectedRevision"] = db.request("info", &Value::Null)?["state"]["revision"].clone();
            match db.request("operationAdmit", &input) {
                Err(error) if attempt < 4 && error.starts_with("ORCHESTRATION_SQLITE_CONFLICT:") => {}
                result => return result_value(result?),
            }
        }
        unreachable!("the final admission returns the result")
    })
}

async fn load(scheduler: &Scheduler, id: &str) -> Result<Value, Error> {
    scheduler
        .request("dispatchStatus", json!({"operationId":id}))
        .await
        .map_err(internal)
}

fn status_dto(operation: &Value) -> Value {
    json!({
        "operation_id":operation["id"],"status":operation["status"],"terminal":terminal(operation),
        "target_session_id":operation["spec"]["targetId"],"execution_session_id":operation["spec"]["chatId"],
        "task_id":operation["spec"]["taskId"],"mode":operation["spec"]["resultMode"],
        "queue_state":operation["queueState"],"queue_position":operation["queuePosition"],
        "queue_length":operation["queueLength"],"result":operation["result"],
        "created_at":operation["createdAt"],"started_at":operation["startedAt"],
        "completed_at":operation["completedAt"],"updated_at":operation["updatedAt"]
    })
}

fn owned(turn: &Turn, operation: &Value) -> Result<(), Error> {
    if router_tools::dispatch_owned_by(turn, operation) {
        Ok(())
    } else {
        Err(Error::new(
            StatusCode::NOT_FOUND,
            "operation_not_found",
            "dispatch operation not found",
        ))
    }
}

async fn admit_dispatch(
    app: &Arc<App>,
    turn: Arc<Turn>,
    request: Dispatch,
    progress: Progress,
) -> Result<Value, Error> {
    let target_key = match &request.target {
        Target::Existing(id) => id.clone(),
        Target::NewTask(spec) => spec.to_string(),
    };
    let identity = request.identity(&turn, &target_key);
    let mode = request.mode;
    let canonical = json!({
        "target":match &request.target {
            Target::Existing(id) => json!({"sessionId":id}),
            Target::NewTask(spec) => json!({"newTask":spec}),
        },
        "message":request.message,"allowTerminal":request.allow_terminal,"mode":mode.as_str(),
        "timeoutMs":request.timeout.map(|timeout| timeout.as_millis() as u64),
    });
    let admission_guard = app.orchestration.dispatch_admission.lock().await;
    let previous = app
        .orchestration
        .request(
            "dispatchByKey",
            json!({
                "sessionId":turn.session_id,"idempotencyKey":identity,
            }),
        )
        .await
        .map_err(internal)?;
    let operation = if previous["spec"]["canonicalRequest"].is_object() {
        if previous["spec"]["canonicalRequest"] != canonical {
            return Err(conflict("idempotency_conflict"));
        }
        let mut previous = previous;
        previous["idempotent"] = json!(true);
        previous
    } else {
        let label = {
            let records = app.session_records().map_err(internal)?;
            let session = turn.session_id.clone();
            blocking(move || {
                let rows = crate::ws_chat_native::session_records(&records)?;
                Ok(crate::ws_chat_native::find_session_record(&rows, &session)
                    .and_then(|r| r.get("label"))
                    .map(multicc_core::js::js_to_string)
                    .map(|s| s.to_string_lossy())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(session))
            })
            .await
            .map_err(internal)?
        };
        let target = match &request.target {
            Target::Existing(id) => chat::dispatch_target(app, id, request.allow_terminal).await,
            Target::NewTask(spec) => {
                chat::create_dispatch_target(
                    app,
                    &turn.session_id,
                    &request.creation_client_id(&turn, &identity),
                    spec.clone(),
                )
                .await
            }
        }
        .map_err(target_error)?;
        let target_id = target["chatId"]
            .as_str()
            .ok_or_else(|| conflict("target_execution_unavailable"))?;
        let id = request
            .local_receipt_id(&turn, target_id, &identity)
            .unwrap_or_else(|| {
                format!(
                    "op_{}",
                    &hash(&[request.tool(), &turn.session_id, target_id, &identity])[..24]
                )
            });
        let spec = json!({
            "targetId":target["chatId"],"chatId":target["chatId"],"taskId":target["taskId"],
            "message":request.local_message(&turn, &label, Some(&id)),
            "resultMode":mode.as_str(),"oneWay":mode == DispatchMode::OneWay,
            "taskStart":matches!(&request.target, Target::NewTask(_)),"taskSource":"dispatch",
            "taskText":request.message,"nativeStandalone":true,"allowTerminal":request.allow_terminal,
            "canonicalRequest":canonical,
        });
        let scheduler = app.orchestration.clone();
        let origin = turn.session_id.clone();
        blocking(move || admission(&scheduler, &origin, &id, &identity, spec, None))
            .await
            .map_err(internal)?
    };
    drop(admission_guard);
    if operation["id"].is_null() {
        return Err(conflict("idempotency_conflict"));
    }
    let operation_id = operation["id"]
        .as_str()
        .ok_or_else(|| conflict("invalid_operation"))?;
    app.orchestration.wake();
    let mut current = load(&app.orchestration, operation_id).await?;
    if mode != DispatchMode::Sync {
        let mut response = status_dto(&current);
        response["ok"] = json!(true);
        response["duplicate"] = operation["idempotent"].clone();
        response["queued"] = json!(current["queueState"] == "queued");
        return Ok(response);
    }

    let end = tokio::time::Instant::now() + request.timeout.unwrap_or(Duration::from_secs(3600));
    let mut previous = Value::Null;
    loop {
        if terminal(&current) {
            let mut response = status_dto(&current);
            response["ok"] = json!(current["status"] == "completed");
            return Ok(response);
        }
        let status = status_dto(&current);
        if status != previous {
            progress.send(status.clone()).await;
            previous = status;
        }
        if tokio::time::Instant::now() >= end {
            return Err(Error::new(
                StatusCode::REQUEST_TIMEOUT,
                "dispatch_wait_timeout",
                "dispatch is still admitted",
            ));
        }
        tokio::time::sleep_until(
            (tokio::time::Instant::now() + Duration::from_millis(200)).min(end),
        )
        .await;
        current = load(&app.orchestration, operation_id).await?;
    }
}

async fn status(
    app: &App,
    turn: &Turn,
    id: Option<String>,
    target: Option<String>,
    active: bool,
    limit: u32,
) -> Result<Value, Error> {
    if let Some(id) = id {
        let op = load(&app.orchestration, &id).await?;
        owned(turn, &op)?;
        return Ok(json!({"ok":true,"dispatch":status_dto(&op)}));
    }
    let rows = app
        .orchestration
        .request(
            "dispatchStatus",
            json!({
                "sessionId":turn.session_id,"targetId":target,"activeOnly":active,"limit":limit,
            }),
        )
        .await
        .map_err(internal)?;
    let dispatches: Vec<_> = rows
        .as_array()
        .into_iter()
        .flatten()
        .filter(|op| router_tools::dispatch_owned_by(turn, op))
        .map(status_dto)
        .collect();
    Ok(json!({"ok":true,"dispatches":dispatches,"count":dispatches.len()}))
}

async fn cancel(
    app: &App,
    turn: &Turn,
    id: String,
    reason: String,
    running: bool,
) -> Result<Value, Error> {
    let op = load(&app.orchestration, &id).await?;
    owned(turn, &op)?;
    let target = op["spec"]["chatId"].as_str().unwrap_or_default();
    let settled = chat::cancel_dispatch(
        app,
        target,
        json!({
            "action":"cancel","operationId":id,"sessionId":turn.session_id,
            "reason":reason,"cancelRunning":running,"at":now(),
        }),
    )
    .await
    .map_err(internal)?;
    if settled["interrupt"] == true || settled["cancellationPending"] == true {
        let end = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let current = load(&app.orchestration, &id).await?;
            if terminal(&current) {
                return settle_response(
                    app,
                    &id,
                    json!({
                        "ok":true,"operation":current,"duplicate":settled["duplicate"],
                    }),
                );
            }
            if tokio::time::Instant::now() >= end {
                return Ok(json!({"ok":true,"accepted":true,"operation_id":id,
                    "status":current["status"],"cancellation_pending":true}));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    settle_response(app, &id, settled)
}

fn settle_response(app: &App, id: &str, settled: Value) -> Result<Value, Error> {
    if settled["ok"] != true {
        let code = settled["code"].as_str().unwrap_or("dispatch_settle_failed");
        let status = match code {
            "forbidden" => StatusCode::FORBIDDEN,
            "operation_not_found" => StatusCode::NOT_FOUND,
            _ => StatusCode::CONFLICT,
        };
        return Err(Error::new(status, code, code));
    }
    app.orchestration.wake();
    Ok(json!({
        "ok":settled["operation"]["status"] == "completed" || settled["operation"]["status"] == "cancelled",
        "accepted":true,"status":settled["operation"]["status"],"operation_id":id,
        "duplicate":settled["duplicate"],
        "already_terminal":settled["duplicate"] == true,
        "corrected":settled["corrected"],
    }))
}

async fn receipt(app: &App, turn: &Turn, request: Receipt) -> Result<Value, Error> {
    let operation = load(&app.orchestration, &request.operation_id).await?;
    if operation["spec"]["remoteMachineId"].is_string() {
        return Err(Error::new(
            StatusCode::FORBIDDEN,
            "dispatch_execution_mismatch",
            "dispatch receipt must come from the remote execution",
        ));
    }
    let action = request.authorize(turn, &operation)?;
    if operation["spec"]["taskId"] != turn.task_id.as_str() {
        return Err(Error::new(
            StatusCode::FORBIDDEN,
            "dispatch_execution_mismatch",
            "dispatch belongs to another execution",
        ));
    }
    let (payload, correct_missing_receipt) = match action {
        ReceiptAction::Duplicate(value) => return Ok(value),
        ReceiptAction::Settle {
            payload,
            correct_missing_receipt,
        } => (payload, correct_missing_receipt),
    };
    let entry = chat::active_entry(app, &turn.session_id, &turn.turn_id)
        .await
        .map_err(internal)?;
    let settled = app.orchestration.request("dispatchSettle", json!({
        "action":"receipt","operationId":request.operation_id,"sessionId":turn.session_id,
        "originDispatchId":turn.origin_dispatch_id,"taskId":turn.task_id,"activeEntryId":entry,
        "correctMissingReceipt":correct_missing_receipt,"result":payload,"at":now(),
    })).await.map_err(internal)?;
    settle_response(app, &request.operation_id, settled)
}

/// The enclosing Router owner delegates only these operations to the scheduler.
pub(crate) async fn dispatch(
    app: &Arc<App>,
    turn: Arc<Turn>,
    call: Call,
    progress: Progress,
) -> Option<Result<Value, Error>> {
    Some(match call {
        Call::Dispatch(request) if request.machine_id.is_none() => {
            admit_dispatch(app, turn, request, progress).await
        }
        Call::DispatchStatus {
            operation_id,
            target_session_id,
            active_only,
            limit,
        } => {
            status(
                app,
                &turn,
                operation_id,
                target_session_id,
                active_only,
                limit,
            )
            .await
        }
        Call::DispatchCancel {
            operation_id,
            reason,
            cancel_running,
        } => cancel(app, &turn, operation_id, reason, cancel_running).await,
        Call::DispatchReceipt(request) => receipt(app, &turn, request).await,
        _ => return None,
    })
}

#[allow(dead_code)]
// kept: not reachable from the Rust front door yet; wiring lands with the remaining no-node batches
pub(crate) fn handles(call: &Call) -> bool {
    match call {
        Call::Dispatch(request) => request.machine_id.is_none(),
        Call::DispatchStatus { .. } | Call::DispatchCancel { .. } | Call::DispatchReceipt(_) => {
            true
        }
        _ => false,
    }
}

pub(super) async fn drain(app: &Arc<App>) -> Result<(), String> {
    let scheduler = &app.orchestration;
    let timers = scheduler
        .request("timerDue", json!({"at":now(),"includeReady":true}))
        .await?;
    for timer in timers.as_array().into_iter().flatten() {
        let Some(session) = timer["sessionId"].as_str() else {
            continue;
        };
        let Some(timer_id) = timer["id"].as_str() else {
            continue;
        };
        let binding = match chat::dispatch_target(app, session, true).await {
            Ok(binding) => binding,
            // A temporarily unavailable execution leaves the durable timer due.
            Err(_) => continue,
        };
        let spec = json!({
            "targetId":session,"chatId":session,"taskId":binding["taskId"],"message":timer["message"],
            "resultMode":"none","oneWay":true,"taskStart":false,"taskSource":"scheduled-message",
            "taskText":timer["message"],"nativeStandalone":true,
        });
        let scheduler = scheduler.clone();
        let (session, timer) = (session.to_owned(), timer_id.to_owned());
        blocking(move || {
            let id = format!("op_{}", &hash(&[&timer])[..24]);
            admission(&scheduler, &session, &id, &timer, spec, Some(&timer))
        })
        .await?;
    }
    let ready = match timers.get("ready") {
        Some(ready) if ready.is_array() => ready.clone(),
        _ => {
            scheduler
                .request("schedulerReadySessions", json!({"at":now()}))
                .await?
        }
    };
    for session in ready
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        if let Err(error) = chat::wake_session(app, session).await {
            eprintln!("[multicc-gateway] orchestration dispatch wake failed: {error}");
        }
    }
    Ok(())
}

pub(super) fn owns(route: Route) -> bool {
    matches!(
        route,
        Route::ScheduledMessagePost
            | Route::ScheduledMessagesGet
            | Route::ScheduledMessageDelete
            | Route::SessionTasks
            | Route::SessionDispatches
            | Route::SessionQueue
            | Route::SessionQueueAction
    )
}

fn answer(status: u16, body: Value) -> Value {
    json!({"status":status,"body":body})
}

fn text(value: &Value) -> &str {
    value.as_str().map(js_trim).unwrap_or_default()
}

fn http_dispatch(op: &Value, session: &str) -> Value {
    let spec = &op["spec"];
    json!({
        "operationId":op["id"],"status":op["status"],"terminal":terminal(op),
        "relation":if op["ownerSessionId"] == session {
            if spec["chatId"] == session { "self" } else { "owner" }
        } else { "target" },
        "ownerSessionId":op["ownerSessionId"],"targetSessionId":spec["targetId"],
        "executionSessionId":spec["chatId"],"taskId":spec["taskId"],"mode":spec["resultMode"],
        "queueState":op["queueState"],"queuePosition":op["queuePosition"],"queueLength":op["queueLength"],
        "createdAt":op["createdAt"],"startedAt":op["startedAt"],"completedAt":op["completedAt"],"updatedAt":op["updatedAt"],
    })
}

pub(super) async fn http(app: &App, route: Route, request: &Value) -> Result<Value, String> {
    let session = text(&request["id"]);
    let b = &request["body"];
    let query = &request["query"];
    let scheduler = &app.orchestration;
    let result = match route {
        Route::ScheduledMessagePost => {
            let message = text(
                b.get("message")
                    .filter(|value| !value.is_null())
                    .unwrap_or(&b["text"]),
            );
            let delay = multicc_core::js::serde::js_to_number(
                b.get("delaySeconds")
                    .filter(|value| !value.is_null())
                    .unwrap_or(&b["delaySec"]),
            );
            if message.is_empty()
                || message.encode_utf16().count() > 262_144
                || !delay.is_finite()
                || delay.fract() != 0.0
                || !(1.0..=604800.0).contains(&delay)
            {
                return Ok(answer(
                    400,
                    json!({"error":"message and an integer delaySeconds between 1 and 604800 are required"}),
                ));
            }
            let client = request["headers"]["idempotency-key"]
                .as_str()
                .filter(|key| !key.is_empty())
                .or(b["clientScheduleId"].as_str())
                .map(str::to_owned)
                .map_or_else(
                    || random_id::random_uuid_v4().map_err(|e| e.to_string()),
                    Ok,
                )?;
            let client: String = js_trim(&client).chars().take(128).collect();
            if client.is_empty() {
                return Ok(answer(400, json!({"error":"clientScheduleId is required"})));
            }
            let delay = delay as i64;
            let id = format!("scheduled:{}", &hash(&[session, &client])[..40]);
            let fingerprint = hash(&[session, message, &delay.to_string()]);
            let mut result = scheduler.request("timerAdmit",json!({"id":id,"sessionId":session,
                "message":message,"clientScheduleId":client,"fingerprint":fingerprint,"delaySeconds":delay,"at":now()
            })).await?;
            if result["ok"] == true {
                result["scheduledMessage"]["duplicate"] = result["duplicate"].clone();
                scheduler.wake();
                return Ok(answer(
                    if result["duplicate"] == true {
                        200
                    } else {
                        201
                    },
                    result,
                ));
            }
            answer(409, json!({"error":result["code"],"code":result["code"]}))
        }
        Route::ScheduledMessagesGet => {
            let messages = scheduler
                .request("timerList", json!({"sessionId":session}))
                .await?;
            answer(
                200,
                json!({"ok":true,"count":messages.as_array().map(Vec::len),"scheduledMessages":messages}),
            )
        }
        Route::ScheduledMessageDelete => {
            let result = scheduler
                .request(
                    "timerCancel",
                    json!({"id":request["messageId"],"sessionId":session,"at":now()}),
                )
                .await?;
            mutation(result)
        }
        Route::SessionTasks => {
            let (op, input) = if let Some(ids) = query.get("taskIds") {
                ("taskActivity", json!({"sessionId":session,"taskIds":ids}))
            } else {
                (
                    "select",
                    json!({"collection":"tasks","options":{"where":{"parentSessionId":session},
                    "orderBy":"updatedAt","descending":true}}),
                )
            };
            let raw = match scheduler.request(op, input).await {
                Err(error) if error.starts_with("ORCHESTRATION_TASK_ACTIVITY_INPUT:") => {
                    return Ok(answer(
                        400,
                        json!({"error":error.trim_start_matches("ORCHESTRATION_TASK_ACTIVITY_INPUT:")}),
                    ))
                }
                result => result?,
            };
            let tasks = raw["rowsJson"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|row| {
                    let raw = row.as_str().ok_or("missing task JSON")?;
                    multicc_core::json_lenient::from_str::<Value>(raw).map_err(|e| e.to_string())
                })
                .collect::<Result<Vec<_>, String>>()?;
            answer(200, json!({"tasks":tasks,"count":tasks.len()}))
        }
        Route::SessionDispatches => {
            let active = text(&query["activeOnly"]) != "false";
            let relation = match text(&query["relation"]) {
                "" | "both" => "both",
                "owner" => "owner",
                "target" => "target",
                _ => return Ok(answer(400, json!({"error":"invalid relation"}))),
            };
            let rows = scheduler
                .request(
                    "dispatchStatus",
                    json!({"sessionId":session,"relation":relation,
                "activeOnly":active,"limit":text(&query["limit"]).parse::<u32>().unwrap_or(100)}),
                )
                .await?;
            let dispatches: Vec<_> = rows
                .as_array()
                .into_iter()
                .flatten()
                .map(|op| http_dispatch(op, session))
                .collect();
            answer(
                200,
                json!({"ok":true,"sessionId":session,"activeOnly":active,"count":dispatches.len(),
                "dispatches":dispatches,"authoritative":"durable_operation_plus_target_fifo"}),
            )
        }
        Route::SessionQueue => {
            let queue = scheduler
                .request("schedulerQueue", json!({"sessionId":session,"at":now()}))
                .await?;
            answer(200, json!({"ok":true,"queue":queue}))
        }
        Route::SessionQueueAction => {
            queue_action(
                app,
                session,
                b,
                request["headers"]["idempotency-key"]
                    .as_str()
                    .or(b["idempotencyKey"].as_str()),
            )
            .await?
        }
        _ => return Err("invalid standalone scheduler route".into()),
    };
    Ok(result)
}

/// Cross-machine rescue entry: run a queue control action exactly like the
/// local `POST /api/sessions/:id/queue/action` endpoint, but invoked through
/// the cross-machine grant front door so a paired machine can revive a
/// session whose consumer died (insert_queued / resolve / resume).
pub(crate) async fn cross_machine_queue_action(
    app: &App,
    session: &str,
    body: Value,
) -> Result<Value, String> {
    queue_action(app, session, &body, body["idempotencyKey"].as_str()).await
}

fn mutation(mut result: Value) -> Value {
    if result["ok"] == true {
        return answer(200, result);
    }
    let status = match result["code"].as_str() {
        Some("not_found" | "queued_entry_not_found") => 404,
        Some("invalid_action" | "queued_entry_text_required") => 400,
        _ => 409,
    };
    result["error"] = result["code"].clone();
    answer(status, result)
}

async fn queue_action(
    app: &App,
    session: &str,
    body: &Value,
    key: Option<&str>,
) -> Result<Value, String> {
    let action = text(&body["action"]);
    if !matches!(
        action,
        "cancel"
            | "cancel_queued"
            | "edit_queued"
            | "reorder_queued"
            | "insert_queued"
            | "resolve"
            | "retry"
            | "resume"
            | "skip"
    ) {
        return Ok(answer(400, json!({"error":"invalid_action"})));
    }
    if body["confirm"] != true {
        return Ok(answer(
            409,
            json!({"error":"confirmation_required",
            "note":"This action changes the active task and may advance the FIFO queue."}),
        ));
    }
    let scheduler = &app.orchestration;
    let result = match action {
        "cancel" => chat::cancel_turn(app, session).await?,
        "reorder_queued" => chat::reorder(app, session, body.clone()).await?,
        "cancel_queued" | "edit_queued" | "insert_queued" => {
            if text(&body["entryId"]).is_empty() {
                return Ok(mutation(
                    json!({"ok":false,"code":"queued_entry_not_found"}),
                ));
            }
            if action == "edit_queued" && text(&body["text"]).is_empty() {
                return Ok(mutation(
                    json!({"ok":false,"code":"queued_entry_text_required"}),
                ));
            }
            let input = json!({"sessionId":session,"action":action,"entryId":body["entryId"],
                "reason":body["reason"],"text":text(&body["text"]),"at":now()});
            if action == "insert_queued" {
                chat::queue_control(app, session, "schedulerQueueChange", input).await?
            } else {
                scheduler.request("schedulerQueueChange", input).await?
            }
        }
        "resolve" | "skip" => {
            chat::queue_control(
                app,
                session,
                "schedulerQueueResolve",
                json!({"action":action,"reason":body["reason"]}),
            )
            .await?
        }
        "resume" | "retry" => chat::retry_queue(app, session, body, key).await?,
        _ => unreachable!("already validated action"),
    };
    if result["ok"] == true {
        crate::ws_chat_native::question_delivery::queue_changed(app, session).await;
    }
    scheduler.wake();
    Ok(mutation(result))
}

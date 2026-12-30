//! Standalone peer dispatch backed by the same owner and FIFO as local dispatch.
use std::{sync::Arc, time::Duration};

use multicc_core::{
    cross_machine_dispatch::{owner_matches, CrossMachineEvent, CrossMachineHub},
    js,
    machines::AuthorizedGrant,
    orchestration_store::is_terminal_task_status,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::{app::App, ws_chat_native::orchestration};

const TIMEOUT: Duration = Duration::from_secs(5);
const RECEIPT: &str = include_str!("../../../../core/src/assets/receipt.txt");

type Reply = (u16, Value);
type Failure = (u16, String, String);

fn now() -> i64 {
    multicc_core::auth_runtime::now_ms() as i64
}

fn failure(status: u16, code: impl Into<String>, message: impl Into<String>) -> Failure {
    (status, code.into(), message.into())
}

fn storage(error: String) -> Failure {
    eprintln!("[cross-machine] scheduler request failed: {error}");
    failure(503, "rust_backend_unavailable", "跨机编排暂不可用")
}

fn text<'a>(value: &'a Value, field: &str) -> &'a str {
    value[field].as_str().unwrap_or_default()
}

fn terminal(op: &Value) -> bool {
    is_terminal_task_status(text(op, "status"))
}

fn digest(parts: &[&str]) -> String {
    format!("{:x}", Sha256::digest(parts.join("\0").as_bytes()))
}

fn peer_owner(grant: &AuthorizedGrant) -> String {
    format!("__remote_machine__:{}", grant.owner_id)
}

/// Internal slots that are never dispatch targets regardless of state.
fn target_hidden_kind(session: &Value) -> bool {
    matches!(text(session, "type"), "aux" | "gateway" | "commander")
        || session["taskExecutionSlot"] == true
        || text(session, "id").ends_with("-gw-chat")
}

/// Regular dispatch targets: not an internal slot and not archived. Archived
/// sessions are still admitted when a dispatch is already parked on them (the
/// roster/admit path passes `|| parked.contains(id)` explicitly).
fn target_visible(session: &Value) -> bool {
    !target_hidden_kind(session) && session["archived"] != true
}

async fn read_targets(app: &App) -> Result<(Vec<Value>, Vec<Value>), Failure> {
    crate::app::directory_list::read_records(app, |tables| {
        (
            tables.directories.values().map(js::to_serde).collect(),
            tables.sessions.values().map(js::to_serde).collect(),
        )
    })
    .await
    .map_err(storage)
}

async fn targets(app: &App) -> Result<Value, Failure> {
    let (directories, sessions) = read_targets(app).await?;
    let listed = directories.iter().take(40).map(|dir| json!({
        "id":dir["id"],"name":dir["name"].as_str().or(dir["path"].as_str()).or(dir["id"].as_str()),
        "path":dir["path"],
    })).collect::<Vec<_>>();
    // Sessions with non-terminal dispatches parked on them must stay visible
    // even when archived, and must survive the capped page below.
    let parked = app
        .orchestration
        .request("activeDispatchTargets", json!({}))
        .await
        .map_err(storage)?;
    let parked: std::collections::HashSet<&str> = parked["sessions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|sid| sid.as_str())
        .collect();
    let mut visible = Vec::new();
    for session in sessions
        .iter()
        .filter(|row| target_visible(row) || parked.contains(text(row, "id")))
    {
        let id = text(session, "id");
        let dir = directories.iter().find(|dir| dir["id"] == session["dirId"]);
        let state = app
            .orchestration
            .request("schedulerQueue", json!({"sessionId":id,"at":now()}))
            .await
            .map_err(storage)?;
        let busy = matches!(text(&state, "state"), "running" | "frozen" | "waiting");
        let has_parked = parked.contains(id);
        let mut dto = json!({
            "id":id,"label":session["label"].as_str().or(session["name"].as_str()).unwrap_or(id),
            "kind":session["kind"].as_str().unwrap_or("chat"),"cli":session["cli"],
            "dirId":session["dirId"],"dirName":dir.and_then(|dir| dir["name"].as_str().or(dir["path"].as_str())),
            "busy": busy,
            "archived": session["archived"] == true,
        });
        if session["taskBoundTaskId"].is_string() {
            dto["taskId"] = session["taskBoundTaskId"].clone();
        }
        if has_parked {
            dto["parkedDispatches"] = json!(true);
        }
        visible.push((dto, busy || has_parked));
    }
    // The response page is capped, so stable-sort sessions with live work
    // (busy scheduler or parked dispatches) ahead of idle ones; they must
    // never fall off the roster while a remote caller still has work queued.
    visible.sort_by_key(|(_, boost)| if *boost { 0 } else { 1 });
    let visible = visible
        .into_iter()
        .map(|(dto, _)| dto)
        .take(60)
        .collect::<Vec<_>>();
    Ok(json!({"ok":true,"directories":listed,"sessions":visible}))
}

pub(super) async fn load(app: &App, id: &str) -> Result<Value, Failure> {
    app.orchestration
        .request("dispatchStatus", json!({"operationId":id}))
        .await
        .map_err(storage)
}

async fn by_key(app: &App, owner: &str, key: &str) -> Result<Value, Failure> {
    app.orchestration
        .request(
            "dispatchByKey",
            json!({"sessionId":owner,"idempotencyKey":key}),
        )
        .await
        .map_err(storage)
}

pub(super) async fn store_admission(
    app: &App,
    owner: &str,
    id: &str,
    key: &str,
    spec: Value,
) -> Result<Value, Failure> {
    let scheduler = app.orchestration.clone();
    let (owner, id, key) = (owner.to_owned(), id.to_owned(), key.to_owned());
    let response = tokio::task::spawn_blocking(move || {
        crate::app::orchestration_routes::admit_operation(&scheduler, &owner, &id, &key, spec, None)
    })
    .await
    .map_err(|error| storage(error.to_string()))?
    .map_err(storage)?;
    if response["errorKind"].is_string() {
        return Err(failure(
            409,
            "idempotency_conflict",
            "派工标识已用于其他请求",
        ));
    }
    if !response["id"].is_string() {
        return Err(storage("missing admission result".into()));
    }
    Ok(response)
}

fn receipt(op: &Value) -> Value {
    let spec = &op["spec"];
    let version = op["resultSettles"].as_u64().filter(|n| *n > 0).unwrap_or(1);
    json!({
        "operationId":op["id"],"status":op["status"],"terminal":terminal(op),
        "result":if op["result"].is_object() {op["result"].clone()} else {json!({})},
        "lastError":op["lastError"],"settle":version,"resettle":version > 1,
        "targetSessionId":spec["targetId"],"targetLabel":spec["targetLabel"].as_str().unwrap_or_default(),
        "executionSessionId":spec["chatId"],"taskId":spec["taskId"],
        "completedAt":op["completedAt"].as_i64().or(op["updatedAt"].as_i64()).unwrap_or_else(now),
    })
}

fn queue(op: &Value) -> Value {
    json!({"queueState":op["queueState"],"queuePosition":op["queuePosition"],"queueLength":op["queueLength"]})
}

fn admission_dto(op: &Value, duplicate: bool) -> Value {
    let spec = &op["spec"];
    json!({
        "ok":true,"operationId":op["id"],"status":op["status"],
        "targetSessionId":spec["targetId"],"targetLabel":spec["targetLabel"],
        "executionSessionId":spec["chatId"],"taskId":spec["taskId"],
        "duplicate":duplicate,"queue":queue(op),
    })
}

async fn bind_target(
    app: &Arc<App>,
    grant: &AuthorizedGrant,
    body: &Value,
) -> Result<Value, Failure> {
    let (dirs, sessions) = read_targets(app).await?;
    let target = text(body, "targetSessionId").trim();
    let binding = if !target.is_empty() {
        let record = sessions
            .iter()
            .find(|row| row["id"] == target)
            .ok_or_else(|| failure(404, "target_not_found", "目标会话不存在"))?;
        if !target_visible(record) {
            return Err(failure(403, "target_forbidden", "目标会话不可派工"));
        }
        if record["kind"] == "terminal" && body["allowTerminal"] != true {
            return Err(failure(
                403,
                "terminal_requires_opt_in",
                "终端派工需显式允许",
            ));
        }
        orchestration::dispatch_target(app, target, body["allowTerminal"] == true).await
    } else {
        let mut task = body["newTask"].clone();
        let dir_id = task["dirId"]
            .as_str()
            .or(task["dir_id"].as_str())
            .or_else(|| dirs.first().and_then(|dir| dir["id"].as_str()))
            .ok_or_else(|| failure(400, "dir_id_required", "目标电脑上没有可用工作目录"))?;
        let seed = sessions
            .iter()
            .find(|row| row["dirId"] == dir_id && target_visible(row))
            .ok_or_else(|| {
                failure(
                    404,
                    "target_directory_not_found",
                    "目标目录没有可用的聊天来源",
                )
            })?;
        task["dirId"] = json!(dir_id);
        let client_id = format!(
            "cm_{}",
            &digest(&[&grant.owner_id, text(body, "operationId")])[..40]
        );
        orchestration::create_dispatch_target(app, text(seed, "id"), &client_id, task).await
    };
    binding.map_err(|code| match code.as_str() {
        "target_not_found" | "target_task_not_found" => failure(404, "target_not_found", code),
        "target_directory_not_found" => failure(404, "target_directory_not_found", code),
        "employee_not_found" => failure(404, "employee_not_found", "目标电脑找不到该虚拟员工"),
        "employee_archived" => failure(400, "employee_archived", "目标电脑上的虚拟员工已归档"),
        "invalid_employee_id" => failure(400, "invalid_employee_id", "虚拟员工标识无效"),
        "target_task_terminal" => failure(409, "target_task_terminal", code),
        "target_execution_unavailable" => failure(409, "target_execution_unavailable", code),
        _ => storage(code),
    })
}

async fn admit(app: &Arc<App>, grant: &AuthorizedGrant, body: &Value) -> Result<Value, Failure> {
    let id = text(body, "operationId");
    let key = format!(
        "cm:{}:{}",
        grant.owner_id,
        text(body, "idempotencyKey").trim()
    );
    let owner = peer_owner(grant);
    let mode = text(body, "mode");
    let canonical = json!({
        "operationId":id,"mode":mode,"message":body["message"],
        "targetSessionId":text(body,"targetSessionId").trim(),"newTask":body["newTask"],
        "allowTerminal":body["allowTerminal"] == true,
        "masterSessionId":text(body,"masterSessionId"),"masterLabel":text(body,"masterLabel"),
    });
    let _admission = app.orchestration.dispatch_admission.lock().await;
    let existing = by_key(app, &owner, &key).await?;
    if !existing.is_null() {
        if existing["spec"]["canonicalRemoteRequest"] == canonical {
            app.orchestration.wake();
            return Ok(admission_dto(&existing, true));
        }
        return Err(failure(
            409,
            "idempotency_conflict",
            "派工标识已用于其他请求",
        ));
    }
    if !load(app, id).await?.is_null() {
        return Err(failure(
            409,
            "idempotency_conflict",
            "派工标识已用于其他请求",
        ));
    }
    let target = bind_target(app, grant, body).await?;
    let label = if text(body, "masterLabel").is_empty() {
        text(body, "masterSessionId")
    } else {
        text(body, "masterLabel")
    };
    let verb = if mode == "none" {
        "Dispatched from machine"
    } else {
        "Dispatched (two-way) from machine"
    };
    let mut message = format!(
        "[{verb} \"{}\" by: {label}]\n\n{}",
        grant.name,
        text(body, "message")
    );
    if mode == "async" {
        message.push_str(&RECEIPT.trim_end_matches('\n').replace("{operationId}", id));
    }
    let spec = json!({
        "targetId":if body["newTask"].is_object() {target["chatId"].clone()} else {json!(text(body,"targetSessionId").trim())},
        "chatId":target["chatId"],"taskId":target["taskId"],"targetLabel":target["label"],
        "message":message,"resultMode":mode,"oneWay":mode == "none",
        "taskStart":body["newTask"].is_object(),"taskSource":"dispatch","taskText":body["message"],
        "nativeStandalone":true,"remoteMasterMachineId":grant.owner_id,
        "remoteMasterGrantId":grant.id,"remoteMasterName":grant.name,
        "remoteMasterSessionId":body["masterSessionId"],"canonicalRemoteRequest":canonical,
    });
    let accepted = store_admission(app, &owner, id, &key, spec).await?;
    app.orchestration.wake();
    let op = load(app, text(&accepted, "id")).await?;
    Ok(admission_dto(&op, accepted["idempotent"] == true))
}

async fn find_owned(app: &App, grant: &AuthorizedGrant, id: &str) -> Result<Value, Failure> {
    let op = load(app, id).await?;
    if owner_matches(
        op["spec"]["remoteMasterMachineId"].as_str(),
        &grant.owner_id,
    ) {
        return Ok(op);
    }
    Err(failure(
        404,
        "dispatch_not_found",
        "remote dispatch not found",
    ))
}

async fn cancel_incoming(
    app: &App,
    owner: &str,
    op: &Value,
    body: &Value,
) -> Result<Value, Failure> {
    let id = text(op, "id");
    if terminal(op) {
        return Ok(
            json!({"ok":true,"operationId":id,"status":op["status"],"alreadyTerminal":true}),
        );
    }
    let reason = body["reason"]
        .as_str()
        .unwrap_or("cancelled by remote dispatcher")
        .chars()
        .take(500)
        .collect::<String>();
    let response = orchestration::cancel_dispatch(
        app,
        text(&op["spec"], "chatId"),
        json!({
            "action":"cancel","operationId":id,"sessionId":owner,"reason":reason,"at":now(),
            "cancelRunning":body["cancelRunning"] == true || body["cancel_running"] == true,
        }),
    )
    .await
    .map_err(storage)?;
    if response["code"] == "dispatch_already_started" {
        return Err(failure(
            409,
            "already_running",
            "目标已出队，取消运行中派工需 cancel_running=true",
        ));
    }
    if response["ok"] != true {
        return Err(failure(409, "dispatch_cancel_failed", "远程派工无法取消"));
    }
    if response["interrupt"] == true || response["cancellationPending"] == true {
        let deadline = tokio::time::Instant::now() + TIMEOUT;
        loop {
            let current = load(app, id).await?;
            if terminal(&current) {
                return Ok(
                    json!({"ok":true,"operationId":id,"status":current["status"],"disposition":"running"}),
                );
            }
            if tokio::time::Instant::now() >= deadline {
                return Ok(
                    json!({"ok":true,"operationId":id,"status":current["status"],"cancellationPending":true}),
                );
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    app.orchestration.wake();
    Ok(
        json!({"ok":true,"operationId":id,"status":response["operation"]["status"],"disposition":"queued"}),
    )
}

pub(super) async fn pending(app: &App, owner: &str) -> Result<Vec<Value>, String> {
    let reply = app
        .orchestration
        .request("crossMachinePendingReceipts", json!({"ownerId":owner}))
        .await?;
    Ok(reply["operations"]
        .as_array()
        .into_iter()
        .flatten()
        .map(receipt)
        .collect())
}

pub(crate) struct RemoteProgress {
    hub: Arc<CrossMachineHub>,
    master_machine_id: String,
    operation_id: String,
}

impl RemoteProgress {
    pub(crate) fn text_delta(&self, turn_id: &str, text: &str) {
        if text.is_empty() {
            return;
        }
        self.hub.publish(CrossMachineEvent {
            master_machine_id: self.master_machine_id.clone(),
            event: "progress".to_owned(),
            payload: json!({"operationId":self.operation_id,"progress":{
                "type":"stream_event","turnId":turn_id,"event":{
                    "type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text}
                }
            }}),
        });
    }
}

pub(crate) async fn remote_progress(
    app: &App,
    execution: &str,
    operation_id: &str,
) -> Result<Option<RemoteProgress>, String> {
    let operation = app
        .orchestration
        .request("dispatchStatus", json!({"operationId":operation_id}))
        .await?;
    let spec = &operation["spec"];
    let owner = spec["remoteMasterMachineId"].as_str().filter(|_| {
        spec["resultMode"] == "sync" && spec["chatId"] == execution && !terminal(&operation)
    });
    Ok(owner.map(|owner| RemoteProgress {
        hub: app.cross_machine_hub.clone(),
        master_machine_id: owner.to_owned(),
        operation_id: operation_id.to_owned(),
    }))
}

pub(super) async fn handle(app: &Arc<App>, grant: &AuthorizedGrant, payload: Value) -> Reply {
    let id = text(&payload, "operationId");
    let result = async {
        match text(&payload, "op") {
            "cross-machine-targets" => targets(app).await,
            "cross-machine-admit" => admit(app, grant, &payload["body"]).await,
            "cross-machine-status" => {
                let op = find_owned(app, grant, id).await?;
                let mut dto = receipt(&op);
                for key in [
                    "createdAt",
                    "startedAt",
                    "updatedAt",
                    "queueState",
                    "queuePosition",
                    "queueLength",
                ] {
                    dto[key] = op[key].clone();
                }
                Ok(json!({"ok":true,"dispatch":dto}))
            }
            "cross-machine-cancel" => {
                let op = find_owned(app, grant, id).await?;
                cancel_incoming(app, &peer_owner(grant), &op, &payload["body"]).await
            }
            "cross-machine-ack" => {
                let response = app.orchestration.request("crossMachineAck", json!({
                    "ownerId":grant.owner_id,"operationId":id,"settle":payload["settle"],"at":now(),
                })).await.map_err(storage)?;
                match text(&response, "code") {
                    "dispatch_not_found" => Err(failure(
                        404,
                        "dispatch_not_found",
                        "remote dispatch not found",
                    )),
                    "invalid_receipt_settle" => {
                        Err(failure(409, "invalid_receipt_settle", "回执版本尚未产生"))
                    }
                    _ => Ok(response),
                }
            }
            "cross-machine-session-queue" => {
                let sid = text(&payload, "sessionId");
                if sid.is_empty() {
                    return Err(failure(400, "invalid_session_id", "缺少 sessionId"));
                }
                let queue = app
                    .orchestration
                    .request("schedulerQueue", json!({"sessionId":sid,"at":now()}))
                    .await
                    .map_err(storage)?;
                Ok(json!({"ok":true,"queue":queue}))
            }
            "cross-machine-session-queue-action" => {
                let sid = text(&payload, "sessionId");
                if sid.is_empty() {
                    return Err(failure(400, "invalid_session_id", "缺少 sessionId"));
                }
                let answer = crate::app::orchestration_routes::cross_machine_queue_action(
                    app,
                    sid,
                    payload["body"].clone(),
                )
                .await
                .map_err(storage)?;
                let status = answer["status"].as_u64().unwrap_or(500) as u16;
                let body = answer["body"].clone();
                if (200..400).contains(&status) {
                    Ok(body)
                } else {
                    // The local endpoint answers some rejections (e.g.
                    // confirmation_required) with `error` but no `code`; pass
                    // whichever field is present so callers see the real code.
                    let code = body["code"]
                        .as_str()
                        .or(body["error"].as_str())
                        .unwrap_or("session_queue_action_failed")
                        .to_string();
                    let error = body["error"].as_str().unwrap_or(&code).to_string();
                    Err((status, code, error))
                }
            }
            _ => Err(failure(404, "unknown_operation", "未知跨机操作")),
        }
    }
    .await;
    match result {
        Ok(value) => (200, value),
        Err((status, code, error)) => (status, json!({"ok":false,"code":code,"error":error})),
    }
}

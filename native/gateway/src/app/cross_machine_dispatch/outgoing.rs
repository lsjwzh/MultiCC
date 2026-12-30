//! Caller-side peer RPCs and restart reconciliation for the existing scheduler.
use std::{
    sync::{Arc, Weak},
    time::Duration,
};

use futures_util::{stream, StreamExt};
use multicc_core::{
    cross_machine_dispatch as wire, machines, orchestration_store::is_terminal_task_status,
};
use serde_json::{json, Value};

use super::native::{load, store_admission};
use super::recover_backoff;
use crate::{app::App, router_tools::Progress};

const DISPATCHES: &str = "/api/cross-machine/dispatches";
const ACK: &str = "/api/cross-machine/receipts/ack";
const TARGETS: &str = "/api/cross-machine/targets";

type Reply = (u16, Value);

fn error(status: u16, code: &str, message: &str) -> Reply {
    (status, json!({"ok":false,"code":code,"error":message}))
}

fn backend_error() -> Reply {
    error(503, "rust_backend_unavailable", "跨机编排暂不可用")
}

fn response(value: Value) -> Reply {
    (
        value["status"]
            .as_u64()
            .and_then(|n| u16::try_from(n).ok())
            .unwrap_or(502),
        value["data"].clone(),
    )
}

fn text<'a>(row: &'a Value, key: &str) -> &'a str {
    row[key].as_str().unwrap_or_default()
}

fn terminal(row: &Value) -> bool {
    is_terminal_task_status(text(row, "status"))
}

async fn request(
    app: &App,
    machine: &str,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> Reply {
    response(
        wire::request_peer_json(
            &app.data_root.to_string_lossy(),
            machine,
            method,
            path,
            body,
        )
        .await,
    )
}

pub(crate) async fn list_machines(app: &App, machine_id: Option<&str>) -> Reply {
    match machine_id {
        Some(machine) => request(app, machine, "GET", TARGETS, None).await,
        None => response(
            machines::operation_value(&app.data_root.to_string_lossy(), "list", Value::Null).await,
        ),
    }
}

async fn write(app: &App, action: &'static str, op: &Value, mut input: Value) -> Result<(), Reply> {
    input["operationId"] = op["id"].clone();
    input["ownerSessionId"] = op["ownerSessionId"].clone();
    input["machineId"] = op["spec"]["remoteMachineId"].clone();
    input["at"] = json!(multicc_core::auth_runtime::now_ms() as i64);
    match app.orchestration.request(action, input).await {
        Ok(result) if result["ok"] == true => Ok(()),
        _ => Err(backend_error()),
    }
}

fn remote_id(op: &Value) -> &str {
    op["spec"]["remoteOperationId"]
        .as_str()
        .unwrap_or_else(|| text(op, "id"))
}

async fn observe_receipt(app: &App, op: &Value, receipt: &Value) -> Result<(), Reply> {
    if receipt["operationId"] != remote_id(op) || !terminal(receipt) {
        return Err(error(
            502,
            "invalid_remote_receipt",
            "目标电脑返回的回执与派工不匹配",
        ));
    }
    let settle = receipt["settle"]
        .as_u64()
        .filter(|n| *n > 0)
        .ok_or_else(|| error(502, "invalid_remote_receipt", "目标电脑返回了无效回执版本"))?;
    write(
        app,
        "crossMachineReceipt",
        op,
        json!({
            "status":receipt["status"],"result":receipt["result"],"settle":settle,
        }),
    )
    .await?;
    app.orchestration.wake();
    if op["crossMachineSentAck"].as_u64().unwrap_or_default() >= settle {
        return Ok(());
    }
    let ack = json!({"operationId": remote_id(op), "settle":settle});
    let (status, body) = request(
        app,
        text(&op["spec"], "remoteMachineId"),
        "POST",
        ACK,
        Some(&ack),
    )
    .await;
    if status == 200
        && body["ok"] == true
        && body["operationId"] == remote_id(op)
        && body["ackedSettle"]
            .as_u64()
            .is_some_and(|value| value >= settle)
    {
        write(app, "crossMachineAckSent", op, json!({"settle":settle})).await?;
    }
    Ok(())
}

async fn send_admission(app: &App, op: &Value) -> Reply {
    let spec = &op["spec"];
    let (status, mut dto) = request(
        app,
        text(spec, "remoteMachineId"),
        "POST",
        DISPATCHES,
        Some(&spec["remoteRequest"]),
    )
    .await;
    if status == 200 && dto["ok"] == true && dto["operationId"] == remote_id(op) {
        if let Err(reply) = write(
            app,
            "crossMachineObserve",
            op,
            json!({"status":dto["status"]}),
        )
        .await
        {
            return reply;
        }
    } else if status == 200 {
        return error(
            502,
            "invalid_remote_admission",
            "目标电脑返回了不匹配的派工标识",
        );
    } else if matches!(status, 400 | 404 | 409 | 413) && dto["code"] != "machine_not_found" {
        if let Err(reply) =
            write(app, "crossMachineReject", op, json!({"error":dto["error"]})).await
        {
            return reply;
        }
        app.orchestration.wake();
    }
    if let Some(fields) = dto.as_object_mut() {
        fields.insert("operationId".into(), op["id"].clone());
    }
    (status, dto)
}

/// 11 validates the turn lease and computes its stable operation/idempotency
/// keys before creating the peer request. Only the scheduler records dispatch.
pub(crate) async fn dispatch_remote(
    app: &Arc<App>,
    owner_session: &str,
    origin_dispatch: Option<&str>,
    machine: &str,
    mut body: Value,
    timeout: Option<Duration>,
    progress: &Progress,
) -> Reply {
    if let Some(parent) = origin_dispatch {
        match load(app, parent).await {
            Ok(operation) if operation["spec"]["remoteMasterMachineId"].is_string() => {
                return error(400, "cross_machine_multihop_denied", "不支持多跳跨机派发");
            }
            Ok(_) => {}
            Err(_) => return backend_error(),
        }
    }
    if !body.is_object() {
        return error(400, "invalid_payload", "请求体必须是 JSON 对象");
    }
    body["masterSessionId"] = json!(owner_session);
    if let Err((status, code, message)) = wire::validate_admit_body(&body) {
        return error(status, code, message);
    }
    let id = text(&body, "operationId");
    let key = text(&body, "idempotencyKey");
    let mode = text(&body, "mode");
    let spec = json!({
        "targetId":body["targetSessionId"],"chatId":body["targetSessionId"],"resultMode":mode,
        "oneWay":mode == "none","remoteMachineId":machine,"remoteOperationId":id,
        "remoteRequest":body,"message":body["message"],"nativeStandalone":true,
    });
    let op = match store_admission(app, owner_session, id, key, spec).await {
        Ok(op) => op,
        Err((status, code, message)) => return error(status, &code, &message),
    };
    if terminal(&op) && !op["crossMachineAdmissionError"].is_null() {
        return error(
            409,
            "remote_admission_rejected",
            text(&op, "crossMachineAdmissionError"),
        );
    }
    let reply = send_admission(app, &op).await;
    if mode != "sync" || reply.0 != 200 {
        return reply;
    }
    let (_stop_progress, stopped) = tokio::sync::watch::channel(false);
    let root = app.data_root.to_string_lossy().into_owned();
    let (peer, observed_id, sender) = (machine.to_owned(), id.to_owned(), progress.clone());
    tokio::spawn(async move {
        wire::stream_peer_receipts(root, peer, stopped, move |message| {
            let event: Value = serde_json::from_str(&message).unwrap_or_default();
            let sender = sender.clone();
            let progress = (event["event"] == "progress"
                && event["data"]["operationId"] == observed_id)
                .then(|| event["data"]["progress"].clone());
            async move {
                if let Some(value) = progress {
                    return sender.send(value).await;
                }
                true
            }
        })
        .await;
    });
    let end = tokio::time::Instant::now() + timeout.unwrap_or(Duration::from_secs(3600));
    let mut previous = Value::Null;
    loop {
        let result = match tokio::time::timeout_at(end, refresh(app, &op)).await {
            Ok(result) => result,
            Err(_) => break,
        };
        if result.0 == 200 && result.1["dispatch"]["terminal"] == true {
            return result;
        }
        if result.0 == 200 && previous != result.1["dispatch"] {
            previous = result.1["dispatch"].clone();
            if !progress.send(previous.clone()).await {
                break;
            }
        }
        tokio::time::sleep_until(
            (tokio::time::Instant::now() + Duration::from_millis(500)).min(end),
        )
        .await;
    }
    (
        408,
        json!({"ok":false,"operationId":id,"code":"dispatch_wait_timeout"}),
    )
}

async fn refresh(app: &App, op: &Value) -> Reply {
    let peer = text(&op["spec"], "remoteMachineId");
    let id = remote_id(op);
    let path = format!("{DISPATCHES}/{id}");
    let reply = request(app, peer, "GET", &path, None).await;
    if reply.0 == 200 {
        let dto = &reply.1["dispatch"];
        if dto["operationId"] != remote_id(op) {
            return error(502, "invalid_remote_status", "目标电脑返回了不匹配的状态");
        }
        if dto["terminal"] == true {
            if let Err(reply) = observe_receipt(app, op, dto).await {
                return reply;
            }
        } else if op["crossMachineAdmitted"] != true
            || (op["status"] == "admitted" && dto["status"] == "running")
        {
            if let Err(reply) = write(
                app,
                "crossMachineObserve",
                op,
                json!({"status":dto["status"]}),
            )
            .await
            {
                return reply;
            }
        }
    }
    reply
}

async fn owner_dispatch(app: &App, owner: &str, id: &str) -> Result<Option<Value>, Reply> {
    let op = load(app, id).await.map_err(|_| backend_error())?;
    if !op["spec"]["remoteMachineId"].is_string() {
        return Ok(None);
    }
    if op["ownerSessionId"] != owner {
        return Err(error(
            404,
            "operation_not_found",
            "dispatch operation not found",
        ));
    }
    Ok(Some(op))
}

/// Some when the operation is remote (including access denial); None delegates
/// to the local operation adapter.
pub(crate) async fn status_remote(app: &App, owner: &str, id: &str) -> Option<Reply> {
    let op = match owner_dispatch(app, owner, id).await {
        Ok(value) => value?,
        Err(reply) => return Some(reply),
    };
    let refreshed = refresh(app, &op).await;
    if terminal(&op) && refreshed.0 != 200 {
        return Some((
            200,
            json!({"ok":true,"dispatch":{
                "operationId":id,"status":op["status"],"terminal":true,"result":op["result"],
            }}),
        ));
    }
    Some(refreshed)
}

async fn send_cancel(app: &App, op: &Value, body: &Value) -> Reply {
    let path = format!("{DISPATCHES}/{}/cancel", remote_id(op));
    let reply = request(
        app,
        text(&op["spec"], "remoteMachineId"),
        "POST",
        &path,
        Some(body),
    )
    .await;
    if reply.0 == 200 {
        refresh(app, op).await;
    }
    reply
}

pub(crate) async fn cancel_remote(app: &App, owner: &str, id: &str, body: Value) -> Option<Reply> {
    let op = match owner_dispatch(app, owner, id).await {
        Ok(value) => value?,
        Err(reply) => return Some(reply),
    };
    if terminal(&op) {
        return Some((
            200,
            json!({"ok":true,"operationId":id,"status":op["status"],"alreadyTerminal":true}),
        ));
    }
    let body = json!({"reason":body["reason"],
        "cancelRunning":body["cancelRunning"] == true || body["cancel_running"] == true});
    if let Err(reply) = write(
        app,
        "crossMachineCancelRequested",
        &op,
        json!({"cancel":body}),
    )
    .await
    {
        return Some(reply);
    }
    Some(send_cancel(app, &op, &body).await)
}

/// False when the peer could not be reached or rejected the exchange, which
/// is what puts the operation on the retry ladder.
async fn reconcile(app: &App, op: &Value) -> bool {
    if op["crossMachineCancel"].is_object() && !terminal(op) {
        return send_cancel(app, op, &op["crossMachineCancel"]).await.0 == 200;
    }
    if op["spec"]["remoteRequest"].is_object()
        && op["crossMachineAdmitted"] != true
        && send_admission(app, op).await.0 != 200
    {
        return false;
    }
    refresh(app, op).await.0 == 200
}

/// Start once after the 09 owner has recovered. The weak owner lets daemon
/// shutdown drop the worker, and bounded batches isolate slow peers. Each
/// operation carries its own failure ladder so an unreachable peer costs one
/// request every two minutes instead of one every two seconds.
pub(crate) async fn recover_remote(app: Weak<App>) {
    let mut after = Value::Null;
    let mut backoff = recover_backoff::Backoff::default();
    loop {
        let Some(app) = app.upgrade() else { break };
        let paging = if let Ok(batch) = app
            .orchestration
            .request("crossMachineOutgoing", json!({"after":after}))
            .await
        {
            after = batch["after"].clone();
            let now = tokio::time::Instant::now();
            let peer = &*app;
            let jobs = batch["operations"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|op| backoff.due(text(op, "id"), now))
                .map(|op| async move { (text(op, "id").to_owned(), reconcile(peer, op).await) })
                .collect::<Vec<_>>();
            let outcomes = stream::iter(jobs)
                .buffer_unordered(8)
                .collect::<Vec<_>>()
                .await;
            let settled = tokio::time::Instant::now();
            for (id, ok) in outcomes {
                backoff.record(&id, ok, settled);
            }
            after.is_string()
        } else {
            after = Value::Null;
            false
        };
        // Only a completed pass proves an operation is gone from the table.
        let now = tokio::time::Instant::now();
        let idle = if paging {
            recover_backoff::MIN_IDLE
        } else {
            backoff.prune(now);
            backoff.idle(now)
        };
        drop(app);
        tokio::time::sleep(idle).await;
    }
}

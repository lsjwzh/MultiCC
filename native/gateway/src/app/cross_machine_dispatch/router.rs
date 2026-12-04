//! Adapter for 11's already-authenticated Router turn.
use std::sync::Arc;

use axum::http::StatusCode;
use serde_json::{json, Value};

use super::{cancel_remote, dispatch_remote, list_machines, status_remote};
use crate::{
    app::App,
    router_tools::{Call, DispatchMode, Error, Progress, Target, Turn},
};

fn router_result((status, body): (u16, Value)) -> Result<Value, Error> {
    if status < 400 {
        return Ok(body);
    }
    let code = body["code"].as_str().unwrap_or("remote_dispatch_failed");
    let detail = body["error"].as_str().unwrap_or("跨机请求失败");
    let detail = match body["operationId"].as_str() {
        Some(id) => format!("{detail} ({id})"),
        None => detail.to_owned(),
    };
    Err(Error::new(
        StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
        code,
        detail,
    ))
}

pub(crate) async fn router(
    app: &Arc<App>,
    turn: &Turn,
    call: &Call,
    progress: &Progress,
) -> Option<Result<Value, Error>> {
    let response = match call {
        Call::ListMachines { machine_id } => list_machines(app, machine_id.as_deref()).await,
        Call::Dispatch(command) => {
            let machine = command.machine_id.as_deref()?;
            let key = match &command.target {
                Target::Existing(id) => format!("{machine}:{id}"),
                Target::NewTask(spec) => {
                    let dir = spec["dirId"].as_str().unwrap_or_default();
                    let title = spec["title"].as_str().unwrap_or_default();
                    format!("{machine}:new_task:{dir}:{title}")
                }
            };
            let identity = command.identity(turn, &key);
            let id = command.peer_operation_id(turn, machine, &key, &identity);
            let mut body = json!({
                "operationId":id,"idempotencyKey":identity,"mode":command.mode.as_str(),
                "message":command.message,"allowTerminal":command.allow_terminal,
            });
            match &command.target {
                Target::Existing(id) => body["targetSessionId"] = json!(id),
                Target::NewTask(spec) => body["newTask"] = spec.clone(),
            }
            let origin =
                (!turn.origin_dispatch_id.is_empty()).then_some(turn.origin_dispatch_id.as_str());
            let (status, mut result) = dispatch_remote(
                app,
                &turn.session_id,
                origin,
                machine,
                body,
                command.timeout,
                progress,
            )
            .await;
            if status == 200 {
                if command.mode == DispatchMode::Sync {
                    result = result["dispatch"].clone();
                    result["ok"] = json!(result["status"] == "completed");
                }
                result["operation_id"] = json!(id);
                result["remote_machine_id"] = json!(machine);
                result["target_session_id"] = result["targetSessionId"].clone();
                result["execution_session_id"] = result["executionSessionId"].clone();
                result["task_id"] = result["taskId"].clone();
                result["queue_state"] = result["queue"]["queueState"].clone();
                result["queue_position"] = result["queue"]["queuePosition"].clone();
                result["queue_length"] = result["queue"]["queueLength"].clone();
            }
            (status, result)
        }
        Call::DispatchStatus {
            operation_id: Some(id),
            ..
        } => status_remote(app, &turn.session_id, id).await?,
        Call::DispatchCancel {
            operation_id,
            reason,
            cancel_running,
        } => {
            cancel_remote(
                app,
                &turn.session_id,
                operation_id,
                json!({
                    "reason":reason,"cancelRunning":cancel_running,
                }),
            )
            .await?
        }
        // The peer-side receipt tool must use the same live turn fence and
        // durable settlement as a local receipt, so 09 owns that call.
        _ => return None,
    };
    Some(router_result(response))
}

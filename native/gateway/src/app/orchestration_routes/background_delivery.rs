//! Standalone HTTP and Router adapters for the shared orchestration scheduler.
mod process;

use std::{path::PathBuf, process::Stdio, sync::Arc, time::Duration};

use axum::http::StatusCode;
use chrono::{DateTime, SecondsFormat, Utc};
use multicc_core::{auth_runtime, js, orchestration_store::wakeup, random_id};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::{
    io::AsyncReadExt,
    process::Command,
    task::{JoinHandle, JoinSet},
};

use super::{valid_http_origin, Route, Scheduler};
use crate::{
    app::App,
    router_tools::{Call, Error, Turn},
    ws_chat_native::question_delivery,
};

const POLL_BYTES: usize = 1024 * 1024;
const POLL_TIMEOUT: Duration = Duration::from_secs(12);

fn clock() -> i64 {
    auth_runtime::now_ms() as i64
}

async fn command(
    scheduler: &Scheduler,
    op: &'static str,
    mut args: Value,
) -> Result<Value, String> {
    args["at"] = json!(clock());
    scheduler.request(op, args).await
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

fn number(value: &Value, default: f64) -> f64 {
    let number = match value {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => js::js_trim(s).parse().ok(),
        Value::Bool(v) => Some(u8::from(*v) as f64),
        _ => None,
    };
    number.filter(|n| n.is_finite()).unwrap_or(default)
}

fn clipped(value: &Value, limit: usize) -> String {
    let value = js::from_serde(value);
    let value = js::js_to_string(&value);
    let units = value.as_units();
    String::from_utf16_lossy(&units[..units.len().min(limit)])
}

fn make_wait(
    session: &str,
    cwd: Option<&std::path::Path>,
    spec: &Value,
) -> Result<(Value, Option<String>), String> {
    let at = clock();
    let mode = match text(&spec["mode"]) {
        mode @ ("delay" | "callback") => mode,
        _ => "poll",
    };
    let id = match spec["id"].as_str() {
        Some(id) => id.to_owned(),
        None => random_id::prefixed_id("wait").map_err(|e| e.to_string())?,
    };
    let mut metadata = json!({});
    for (key, limit) in [
        ("source", 64),
        ("reason", 4096),
        ("registrationFingerprint", 128),
        ("taskId", 128),
        ("originDispatchId", 128),
    ] {
        if spec
            .get(key)
            .is_some_and(|v| js::truthy(&js::from_serde(v)))
        {
            metadata[key] = json!(clipped(&spec[key], limit));
        }
    }
    let key = js::js_trim(text(&spec["dedupeKey"]));
    if key.chars().count() > 256 {
        return Err("dedupeKey exceeds 256 characters".into());
    }
    if !key.is_empty() {
        metadata["dedupeKey"] = json!(key);
    }
    let token = match mode {
        "callback" => {
            let timeout = number(&spec["timeoutSec"], 1800.0).max(10.0);
            metadata["timeoutSec"] = json!(timeout);
            metadata["expireAt"] = json!(at as f64 + timeout * 1000.0);
            Some(random_id::random_uuid_v4().map_err(|e| e.to_string())?)
        }
        "delay" => {
            let delay = spec
                .get("delaySec")
                .filter(|v| !v.is_null())
                .unwrap_or(&spec["delaySeconds"]);
            let delay = number(delay, 1.0).clamp(1.0, 604_800.0);
            metadata["delaySec"] = json!(delay);
            metadata["dueAt"] = json!(at as f64 + delay * 1000.0);
            None
        }
        _ => {
            if text(&spec["pollCmd"]).is_empty() && text(&spec["pollUrl"]).is_empty() {
                return Err("poll mode needs pollCmd or pollUrl".into());
            }
            if text(&spec["untilContains"]).is_empty() && text(&spec["untilRegex"]).is_empty() {
                return Err("poll mode needs untilContains or untilRegex".into());
            }
            let interval = number(&spec["intervalSec"], 15.0).max(3.0);
            let checks = number(&spec["maxChecks"], 40.0).floor().max(1.0) as u64;
            metadata["cwd"] = json!(cwd);
            metadata["intervalSec"] = json!(interval);
            metadata["maxChecks"] = json!(checks);
            metadata["checks"] = json!(0);
            metadata["nextAt"] = json!(at as f64 + interval * 1000.0);
            for key in ["pollCmd", "pollUrl", "untilContains", "untilRegex"] {
                metadata[key] = spec[key].clone();
            }
            if let Some(task) =
                wakeup::detached_target(spec["pollUrl"].as_str(), spec["pollCmd"].as_str())
            {
                metadata["detachedTaskId"] = json!(task);
            }
            None
        }
    };
    let prefix = if spec["injectPrefix"].is_null() {
        String::new()
    } else {
        clipped(&spec["injectPrefix"], 20_000)
    };
    let hash = token
        .as_ref()
        .map(|token| format!("{:x}", Sha256::digest(token.as_bytes())));
    Ok((
        json!({
            "id":id,"sessionId":session,"mode":mode,"status":"pending","injectPrefix":prefix,
            "metadata":metadata,"callbackTokenHash":hash,"createdAt":at,"updatedAt":at,
            "resolvedAt":null,"cancelledAt":null,"resolutionPayloadHash":null,"outboxId":null,
        }),
        token,
    ))
}

fn loopback(app: &App) -> String {
    format!("http://127.0.0.1:{}", app.public_port())
}

fn callback_url(origin: &str, id: &Value, token: &str) -> String {
    format!("{origin}/api/wait/{}/resolve?token={token}", text(id))
}

fn answer(status: u16, body: Value) -> Value {
    json!({"status":status,"body":body})
}

fn problem(status: u16, error: impl Into<String>) -> Value {
    let error: String = error.into();
    answer(status, json!({"error":error}))
}

pub(super) fn owns(route: Route) -> bool {
    matches!(
        route,
        Route::SessionWaitPost
            | Route::SessionWaits
            | Route::V1SessionWaits
            | Route::WaitResolve
            | Route::WaitCancel
            | Route::RunDetached
            | Route::SessionDetached
            | Route::DetachedTask
    )
}

fn public_wait(wait: &Value) -> Value {
    let meta = &wait["metadata"];
    let mut data = json!({
        "id":wait["id"],"session":wait["sessionId"],"sessionId":wait["sessionId"],
        "mode":wait["mode"],"status":wait["status"],"checks":meta["checks"].as_u64().unwrap_or(0),
        "createdAt":wait["createdAt"],"resolvedAt":wait["resolvedAt"],"cancelledAt":wait["cancelledAt"],
    });
    for key in [
        "maxChecks",
        "intervalSec",
        "pollCmd",
        "pollUrl",
        "untilContains",
        "untilRegex",
        "dueAt",
        "reason",
        "dedupeKey",
    ] {
        if let Some(value) = meta.get(key) {
            data[key] = value.clone();
        }
    }
    data
}

fn v1_wait(wait: &Value) -> Value {
    let metadata = &wait["metadata"];
    let created = wait["createdAt"]
        .as_f64()
        .and_then(|at| DateTime::<Utc>::from_timestamp_millis(at as i64))
        .map(|at| at.to_rfc3339_opts(SecondsFormat::Millis, true));
    json!({"id":wait["id"],"sessionId":wait["sessionId"],"mode":wait["mode"],
        "checks":number(&metadata["checks"],0.0).floor().max(0.0) as u64,
        "maxChecks":metadata["maxChecks"].as_f64().map(|n| n.floor().max(1.0) as u64),
        "intervalSec":metadata["intervalSec"].as_f64().map(|n| n.max(1.0)),
        "createdAt":created})
}

pub(super) async fn http(app: &App, route: Route, request: &Value) -> Result<Value, String> {
    let scheduler = &app.orchestration;
    let session = text(&request["id"]);
    let body = &request["body"];
    match route {
        Route::SessionWaitPost => {
            let mut spec = json!({});
            for key in [
                "mode",
                "timeoutSec",
                "delaySec",
                "delaySeconds",
                "intervalSec",
                "maxChecks",
                "pollCmd",
                "pollUrl",
                "untilContains",
                "untilRegex",
                "injectPrefix",
                "dedupeKey",
                "reason",
            ] {
                if let Some(value) = body.get(key) {
                    spec[key] = value.clone();
                }
            }
            let cwd = if matches!(spec["mode"].as_str(), Some("callback" | "delay")) {
                None
            } else {
                Some(question_delivery::cwd(app, session).await?)
            };
            let (wait, token) = match make_wait(session, cwd.as_deref(), &spec) {
                Ok(entry) => entry,
                Err(error) => return Ok(problem(400, error)),
            };
            let saved = command(scheduler, "backgroundWaitRegister", json!({"wait":wait})).await?;
            if saved["ok"] != true {
                return Ok(problem(409, text(&saved["code"])));
            }
            scheduler.wake();
            let mut registered = saved["wait"].clone();
            let fields = registered
                .as_object_mut()
                .ok_or("invalid registered wait")?;
            fields.remove("callbackTokenHash");
            fields.remove("resolutionPayloadHash");
            registered["session"] = json!(session);
            if let Some(key) = saved["wait"]["metadata"].get("dedupeKey") {
                registered["dedupeKey"] = key.clone();
            }
            let origin = request["headers"]["host"]
                .as_str()
                .map(|host| format!("http://{host}"))
                .filter(|origin| valid_http_origin(origin))
                .unwrap_or_else(|| loopback(app));
            registered["ok"] = json!(true);
            registered["dueAt"] = saved["wait"]["metadata"]["dueAt"].clone();
            let token = token.filter(|_| saved["duplicate"] != true);
            registered["callbackUrl"] =
                json!(token
                    .as_ref()
                    .map(|token| callback_url(&origin, &registered["id"], token)));
            registered["token"] = json!(token);
            Ok(answer(200, registered))
        }
        Route::WaitResolve => {
            let token = [
                &request["query"]["token"],
                &request["headers"]["x-wait-token"],
                &body["token"],
            ]
            .into_iter()
            .find(|value| value.as_str().is_some_and(|s| !s.is_empty()))
            .cloned()
            .unwrap_or(Value::Null);
            let data = if let Some(data) = body.get("data") {
                data.clone()
            } else if let Some(object) = body.as_object() {
                let mut object = object.clone();
                object.remove("token");
                Value::Object(object)
            } else if body.is_null() {
                json!("")
            } else {
                body.clone()
            };
            let mut result = command(
                scheduler,
                "backgroundWaitCallback",
                json!({"id":request["wid"],"token":token,"data":data}),
            )
            .await?;
            let ok = result["ok"] == true;
            result["duplicate"] = json!(ok && result["idempotent"] == true);
            let status = if ok {
                result["status"] = json!("resolved");
                scheduler.wake();
                200
            } else {
                let (status, error) = match text(&result["code"]) {
                    "invalid_token" => (403, "bad token"),
                    "not_found" => (404, "wait not found"),
                    "payload_conflict" => (409, "callback payload conflicts with resolved wait"),
                    code => (400, code),
                };
                result["error"] = json!(error);
                status
            };
            Ok(answer(status, result))
        }
        Route::WaitCancel => {
            let result = command(
                scheduler,
                "backgroundWaitCancel",
                json!({"id":request["wid"]}),
            )
            .await?;
            scheduler.wake();
            Ok(answer(
                if result["ok"] == true {
                    200
                } else if result["code"] == "not_found" {
                    404
                } else {
                    409
                },
                result,
            ))
        }
        Route::SessionWaits | Route::V1SessionWaits => {
            let result =
                command(scheduler, "backgroundWaitList", json!({"session":session})).await?;
            let rows = result["waits"].as_array().ok_or("invalid wait rows")?;
            if route == Route::V1SessionWaits {
                Ok(answer(
                    200,
                    json!({"waits":rows.iter().map(v1_wait).collect::<Vec<_>>(),
                    "count":rows.len(),"apiVersion":"v1","requestId":request["requestId"],
                    "correlationId":request["correlationId"]}),
                ))
            } else {
                Ok(answer(
                    200,
                    json!({"waits":rows.iter().map(public_wait).collect::<Vec<_>>(),"stats":result["stats"]}),
                ))
            }
        }
        Route::RunDetached => start_detached(app, session, request).await,
        Route::SessionDetached | Route::DetachedTask => list_detached(app, route, request).await,
        _ => Err("unexpected background delivery route".into()),
    }
}

async fn start_detached(app: &App, session: &str, request: &Value) -> Result<Value, String> {
    let body = &request["body"];
    let cmd = body["command"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(text(&body["cmd"]));
    if js::js_trim(cmd).is_empty() {
        return Ok(problem(400, "command required"));
    }
    let base = question_delivery::cwd(app, session).await?;
    let cwd = body["cwd"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map_or_else(|| base.clone(), |s| base.join(s));
    let label = body["label"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map_or_else(
            || {
                cmd.split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .take(60)
                    .collect()
            },
            |s| js::js_trim(s).to_owned(),
        );
    let interval = number(&body["intervalSec"], 10.0);
    let max = number(&body["maxChecks"], 360.0);
    let spec = json!({
        "command":cmd,"cwd":cwd,"label":label,"daemon":body["daemon"] == true || body["daemon"] == "true",
        "intervalSec":if interval == 0.0 { 10.0 } else { interval.max(3.0) },
        "maxChecks":if max == 0.0 { 360.0 } else { max.max(1.0) },
        "injectPrefix":body["injectPrefix"].as_str().filter(|s| !s.is_empty()).map(str::to_owned)
            .unwrap_or_else(|| format!("[后台任务完成] {label}")),
    });
    let scheduler = app.orchestration.clone();
    let id = random_id::prefixed_id("op").map_err(|e| e.to_string())?;
    let key = request["headers"]["idempotency-key"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or(body["idempotencyKey"].as_str());
    let mut input = json!({
        "id":id,"kind":"detached","backgroundScoped":true,"idValueJson":json!(id).to_string(),
        "ownerValueJson":json!(session).to_string(),"resultValueJson":json!(session).to_string(),
        "specJson":spec.to_string(),"idempotencyKey":key,
    });
    let admitted = tokio::task::spawn_blocking(move || {
        scheduler.with(|owner| {
            input["expectedRevision"] =
                owner.request("info", &Value::Null)?["state"]["revision"].clone();
            owner.request("operationAdmit", &input)
        })
    })
    .await
    .map_err(|e| e.to_string())??;
    if let Some(error) = admitted["message"].as_str() {
        let status = if admitted["errorKind"] == "operation" {
            409
        } else {
            400
        };
        return Ok(answer(
            status,
            json!({"error":error,"operationId":admitted["idJson"].as_str()
            .and_then(|s|serde_json::from_str::<Value>(s).ok())}),
        ));
    }
    let op: Value = serde_json::from_str(
        admitted["resultJson"]
            .as_str()
            .ok_or("invalid detached admission")?,
    )
    .map_err(|e| e.to_string())?;
    // The operation is already durable. Reconcile retries a recoverable spawn
    // failure, so the caller can safely use the operation ID or idempotency key.
    let (mut current, state) = match observe(app, &op, true).await {
        Ok(observed) => observed,
        Err(_) => {
            return Ok(answer(
                400,
                json!({
                    "error":"detached process launch or status failed", "operationId":op["id"],
                }),
            ))
        }
    };
    current["idempotent"] = op["idempotent"].clone();
    Ok(answer(
        200,
        json!({
            "ok":true,"executionKind":"detached_process","workerDispatched":false,"dispatchEndpoint":null,
            "note":"已启动后台 shell 进程；这不会向 worker 会话派活。如需派活，请在发起会话内使用 MultiCC Router MCP 的 route_task 或 dispatch_master。",
            "taskId":current["externalId"],"waitId":null,"pid":state["pid"],"logPath":state["logPath"],
            "intervalSec":current["spec"]["intervalSec"],"maxChecks":current["spec"]["maxChecks"],
            "daemon":current["spec"]["daemon"],"operationId":current["id"],"status":current["status"],
            "duplicate":current["idempotent"] == true,
        }),
    ))
}

async fn observe(app: &App, op: &Value, launch_pending: bool) -> Result<(Value, Value), String> {
    let job = process::Job::new(&app.data_root, text(&op["externalId"]))?;
    let mut state = job.read().await?;
    if op["status"]
        .as_str()
        .is_some_and(multicc_core::orchestration_store::is_terminal_task_status)
    {
        return Ok((op.clone(), state));
    }
    if state["started"] != true && state["done"] != true {
        if !launch_pending {
            return Ok((op.clone(), state));
        }
        state = job
            .launch(
                &op["spec"],
                &app.home_dir,
                text(&op["ownerSessionId"]),
                &loopback(app),
            )
            .await?;
    }
    let (result, text) = process::result(op, &state).unwrap_or((Value::Null, String::new()));
    let current = command(
        &app.orchestration,
        "backgroundDetachedSettle",
        json!({
            "id":op["id"],"externalId":op["externalId"],"result":result,"deliveryText":text,
            "running":state["running"],"pid":state["pid"],
        }),
    )
    .await?;
    if !result.is_null() {
        app.orchestration.wake();
    }
    Ok((current, state))
}

async fn list_detached(app: &App, route: Route, request: &Value) -> Result<Value, String> {
    let rows = command(
        &app.orchestration,
        "backgroundDetachedList",
        json!({
            "session":request["id"],"externalId":request["taskId"],
        }),
    )
    .await?;
    let mut tasks = Vec::new();
    for op in rows.as_array().into_iter().flatten() {
        let job = process::Job::new(&app.data_root, text(&op["externalId"]))?;
        let mut state = job.read().await?;
        if state.is_object() {
            state["operationId"] = op["id"].clone();
            state["status"] = op["status"].clone();
            tasks.push(state);
        }
    }
    if route == Route::SessionDetached {
        return Ok(answer(200, json!({"tasks":tasks})));
    }
    if let Some(state) = tasks.pop() {
        return Ok(answer(200, state));
    }
    // Historical job directories can predate the orchestration ledger.
    let Ok(job) = process::Job::new(&app.data_root, text(&request["taskId"])) else {
        return Ok(problem(404, "task not found"));
    };
    let state = job.read().await?;
    Ok(if state.is_null() {
        problem(404, "task not found")
    } else {
        answer(200, state)
    })
}

fn summary(wait: &Value) -> Value {
    json!({
        "ok":true,"wait_id":wait["id"],"mode":wait["mode"],"status":wait["status"],
        "reason":text(&wait["metadata"]["reason"]),"due_at":wait["metadata"]["dueAt"],
        "created_at":wait["createdAt"],"resolved_at":wait["resolvedAt"],"cancelled_at":wait["cancelledAt"],
    })
}

fn internal(_: String) -> Error {
    Error::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        "background_delivery_failed",
        "background delivery failed",
    )
}

fn router_failure(result: &Value, missing: &str) -> Error {
    match result["code"].as_str() {
        Some("not_found" | "detached_operation_not_found") => Error::new(
            StatusCode::NOT_FOUND,
            missing,
            "resource not found for this session",
        ),
        Some(code) => Error::new(StatusCode::CONFLICT, code, code.replace('_', " ")),
        None => internal(String::new()),
    }
}

pub(crate) fn handles_call(call: &Call) -> bool {
    matches!(
        call,
        Call::RegisterWait(_)
            | Call::ExternalWait { .. }
            | Call::DetachedResult { .. }
            | Call::Question(_)
            | Call::SecretInput(_)
    )
}

/// The owner supplies the callback origin from gateway listener or deployment
/// configuration. It is independent of the Router capability endpoint.
pub(crate) async fn router(
    app: &App,
    turn: &Turn,
    call: Call,
    callback_origin: &str,
) -> Result<Value, Error> {
    let scheduler = &app.orchestration;
    match call {
        Call::Question(signal) | Call::SecretInput(signal) => question_delivery::record(
            app,
            &turn.session_id,
            &turn.turn_id,
            js::from_serde(&signal),
        )
        .await
        .map_err(|result| router_failure(&result, "turn_not_active")),
        Call::RegisterWait(registration) => {
            let callback_origin = callback_origin.strip_suffix('/').unwrap_or(callback_origin);
            if registration.callback && !valid_http_origin(callback_origin) {
                return Err(Error::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "callback_url_unavailable",
                    "gateway callback origin is invalid",
                ));
            }
            let spec = registration.registration(turn);
            let (wait, token) = make_wait(&turn.session_id, None, &spec).map_err(internal)?;
            let saved = command(scheduler, "backgroundWaitRegister", json!({"wait":wait}))
                .await
                .map_err(internal)?;
            if saved["ok"] != true {
                return Err(router_failure(&saved, "external_wait_not_found"));
            }
            scheduler.wake();
            let mut output = summary(&saved["wait"]);
            let duplicate = saved["duplicate"] == true;
            output["duplicate"] = json!(duplicate);
            let instruction = match (registration.callback, duplicate) {
                (true, true) => {
                    output["callback_url"] = Value::Null;
                    output["callback_url_unavailable"] = json!(true);
                    "This is an at-most-once replay. The callback capability is not rotated or re-exposed."
                }
                (true, false) => {
                    let token = token.ok_or_else(|| internal(String::new()))?;
                    output["callback_url"] = json!(callback_url(callback_origin, &saved["wait"]["id"], &token));
                    output["callback_url_unavailable"] = json!(false);
                    "Give this capability URL only to the external producer. End the turn after any remaining work; MultiCC will resume this session when the callback arrives."
                }
                (false, true) => "The existing durable delay remains registered.",
                (false, false) => "The wake-up is durable. End the turn after any remaining work; MultiCC will resume this session when the delay expires.",
            };
            output["instruction"] = json!(instruction);
            Ok(output)
        }
        Call::ExternalWait { wait_id, cancel } => {
            let input = json!({"id":wait_id,"session":turn.session_id,"router":true});
            let mut duplicate = false;
            if cancel {
                let result = command(scheduler, "backgroundWaitCancel", input.clone())
                    .await
                    .map_err(internal)?;
                if result["ok"] != true {
                    return Err(router_failure(&result, "external_wait_not_found"));
                }
                duplicate = result["idempotent"] == true;
                scheduler.wake();
            }
            let result = command(scheduler, "backgroundWaitGet", input)
                .await
                .map_err(internal)?;
            if result["ok"] != true {
                return Err(router_failure(&result, "external_wait_not_found"));
            }
            let mut out = summary(&result["wait"]);
            if cancel {
                out["duplicate"] = json!(duplicate);
            }
            Ok(out)
        }
        Call::DetachedResult {
            operation_id,
            acknowledge_version,
        } => {
            let result = command(
                scheduler,
                "backgroundDetachedResult",
                json!({
                    "id":operation_id,"session":turn.session_id,"version":acknowledge_version,
                }),
            )
            .await
            .map_err(internal)?;
            if result["ok"] != true {
                return Err(router_failure(&result, "detached_operation_not_found"));
            }
            if acknowledge_version.is_some() {
                scheduler.wake();
                if result["queueChange"].is_object() || result["wakeupChanges"].is_object() {
                    question_delivery::queue_changed(app, &turn.session_id).await;
                }
            }
            Ok(result)
        }
        _ => Err(Error::new(
            StatusCode::BAD_REQUEST,
            "invalid_arguments",
            "unsupported delivery operation",
        )),
    }
}

async fn probe(
    app: &App,
    client: &tokio::sync::OnceCell<reqwest::Client>,
    wait: &Value,
) -> Result<Option<String>, String> {
    let meta = &wait["metadata"];
    // Loading the system trust store may take time on macOS. A setup failure
    // must leave the lease for retry, without consuming a poll or its timeout.
    let http = if let Some(url) = meta["pollUrl"].as_str().filter(|s| !s.is_empty()) {
        let client = client
            .get_or_try_init(|| async {
                tokio::task::spawn_blocking(|| {
                    reqwest::Client::builder().timeout(POLL_TIMEOUT).build()
                })
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string())
            })
            .await?;
        Some((client, url))
    } else {
        None
    };
    let output = async {
        if let Some((client, url)) = http {
            let mut response = client.get(url).send().await.ok()?.error_for_status().ok()?;
            let mut bytes = Vec::new();
            while bytes.len() < POLL_BYTES {
                let Some(chunk) = response.chunk().await.ok()? else {
                    break;
                };
                bytes.extend_from_slice(&chunk[..chunk.len().min(POLL_BYTES - bytes.len())]);
            }
            return Some(String::from_utf8_lossy(&bytes).into_owned());
        }
        let poll_cmd = meta["pollCmd"].as_str()?;
        #[cfg(windows)]
        let mut process = {
            use std::os::windows::process::CommandExt;
            let mut c = Command::new("cmd.exe");
            c.args(["/D", "/S", "/C"]);
            c.as_std_mut().raw_arg(format!("\"{poll_cmd}\""));
            c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
            c
        };
        #[cfg(not(windows))]
        let mut process = {
            let mut c = Command::new("/bin/sh");
            c.arg("-c").arg(poll_cmd);
            c
        };
        process
            .current_dir(
                meta["cwd"]
                    .as_str()
                    .map(PathBuf::from)
                    .unwrap_or_else(|| app.home_dir.clone()),
            )
            .env("MULTICC_SESSION_ID", text(&wait["sessionId"]))
            .env("MULTICC_BASE_URL", loopback(app))
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = process.spawn().ok()?;
        let mut output = Vec::new();
        child
            .stdout
            .take()?
            .take((POLL_BYTES + 1) as u64)
            .read_to_end(&mut output)
            .await
            .ok()?;
        if output.len() > POLL_BYTES || !child.wait().await.ok()?.success() {
            return None;
        }
        Some(String::from_utf8_lossy(&output).into_owned())
    };
    Ok(tokio::time::timeout(POLL_TIMEOUT, output)
        .await
        .ok()
        .flatten())
}

async fn polls(
    app: &Arc<App>,
    client: &Arc<tokio::sync::OnceCell<reqwest::Client>>,
    due: Value,
) -> Result<(), String> {
    if due["processed"].as_u64().unwrap_or(0) > 0 {
        // A resolved delay can enqueue work even when there are no HTTP polls.
        app.orchestration.wake();
    }
    let mut cases = JoinSet::new();
    let claims = due["polls"].as_array().ok_or("invalid poll claim batch")?;
    for wait in claims.iter().cloned() {
        let app = Arc::clone(app);
        let client = client.clone();
        cases.spawn(async move {
            let output = probe(&app, &client, &wait).await?;
            let metadata = &wait["metadata"];
            let matched = output.as_ref().is_some_and(|output| {
                if let Some(needle) = metadata["untilContains"].as_str().filter(|s| !s.is_empty()) {
                    output.contains(needle)
                } else {
                    static UNTIL_REGEX_CACHE: std::sync::LazyLock<
                        std::sync::Mutex<std::collections::HashMap<String, Option<regex::Regex>>>,
                    > = std::sync::LazyLock::new(|| {
                        std::sync::Mutex::new(std::collections::HashMap::new())
                    });
                    metadata["untilRegex"]
                        .as_str()
                        .filter(|pattern| !pattern.is_empty())
                        .is_some_and(|pattern| {
                            let mut cache =
                                UNTIL_REGEX_CACHE.lock().unwrap_or_else(|e| e.into_inner());
                            if !cache.contains_key(pattern) {
                                if cache.len() >= 128 {
                                    cache.clear();
                                }
                                let compiled = regex::RegexBuilder::new(pattern)
                                    .size_limit(1 << 20)
                                    .build()
                                    .ok();
                                cache.insert(pattern.to_string(), compiled);
                            }
                            cache
                                .get(pattern)
                                .and_then(|opt| opt.as_ref())
                                .is_some_and(|re| re.is_match(output))
                        })
                }
            });
            command(&app.orchestration, "backgroundWaitFinish", json!({
                "id":wait["id"],"lease":metadata["pollLeaseId"],"matched":matched,"output":output,
            })).await?;
            app.orchestration.wake();
            Ok::<(), String>(())
        });
    }
    let mut error = None;
    while let Some(result) = cases.join_next().await {
        match result {
            Ok(Err(e)) => error = Some(e),
            Err(e) => error = Some(e.to_string()),
            _ => {}
        }
    }
    error.map_or(Ok(()), Err)
}

async fn detached(app: &App, launch_pending: bool) -> Result<(), String> {
    let mut after = String::new();
    loop {
        let active = command(
            &app.orchestration,
            "backgroundDetachedActive",
            json!({"after":after}),
        )
        .await?;
        let Some(rows) = active.as_array().filter(|rows| !rows.is_empty()) else {
            return Ok(());
        };
        for op in rows {
            after = text(&op["id"]).to_owned();
            if observe(app, op, launch_pending).await.is_err() {
                eprintln!("[multicc-gateway] detached reconciliation failed for operation {after}");
            }
        }
    }
}

/// Recover through the shared owner after startup has restored the task FIFO.
/// Return the runtime worker to the daemon for shutdown and reaping.
pub(crate) async fn start(app: &Arc<App>) -> Result<JoinHandle<()>, String> {
    let client = Arc::new(tokio::sync::OnceCell::new());
    let at = clock();
    loop {
        let batch = app
            .orchestration
            .request("backgroundWaitClaim", json!({"recover":true,"at":at}))
            .await?;
        let processed = batch["processed"]
            .as_u64()
            .ok_or("invalid wait recovery batch")?;
        if processed == 0 {
            break;
        }
        app.orchestration.wake();
    }
    detached(app, false).await?;

    let app = Arc::downgrade(app);
    Ok(tokio::spawn(async move {
        loop {
            let Some(app) = app.upgrade() else { break };
            let batch = command(
                &app.orchestration,
                "backgroundWaitClaim",
                json!({"checkDetached":true}),
            )
            .await;
            // Older owners and failed claims still reconcile detached jobs.
            let idle = batch
                .as_ref()
                .is_ok_and(|value| value["detachedIdle"] == true);
            let (waits, jobs) = tokio::join!(async { polls(&app, &client, batch?).await }, async {
                if idle {
                    Ok(())
                } else {
                    detached(&app, true).await
                }
            });
            if waits.is_err() || jobs.is_err() {
                eprintln!("[multicc-gateway] failed to reconcile durable background delivery");
            }
            drop(app);
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }))
}

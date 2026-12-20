//! Persist supervision in the shared session owner and deliver through task receipts.
use super::{express, App};
use axum::{body::Body, http::Response};
use futures_util::{stream, StreamExt};
use multicc_core::{
    chat_history_file, js, orchestration_routes::Route, quota_guard, random_id::random_uuid_v4,
    session_records::SessionRecords, task_store::TaskStore, unattended as rules,
};
use serde_json::{json, Value};
use std::sync::Arc;

const STATE: &str = "unattended";
const WORK: &str = "_nativeUnattendedWork";

fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn rule(apply: fn(&str) -> Result<String, String>, input: Value) -> Result<Value, String> {
    serde_json::from_str(&apply(&input.to_string())?).map_err(|error| error.to_string())
}

fn limits() -> Value {
    json!({
        "maxDurationMinutesDefault":rules::MAX_DURATION_DEFAULT,
        "maxDurationMinutesMin":rules::MAX_DURATION_MIN,
        "maxDurationMinutesMax":rules::MAX_DURATION_LIMIT
    })
}

fn snapshot(state: &Value) -> Value {
    json!({"ok":true,"unattended":state,"limits":limits()})
}

fn failure(code: &str) -> Value {
    json!({"ok":false,"error":code,"unattended":null,"limits":limits()})
}

fn fresh(config: &Value, deadline: &Value, at: i64) -> Value {
    json!({
        "status":"active","goal":config["goal"],"criteria":config["criteria"],
        "maxDurationMinutes":deadline["maxDurationMinutes"],"rounds":0,
        "startedAt":deadline["startedAt"],"deadlineAt":deadline["deadlineAt"],"updatedAt":at,
        "lastVerdict":null,"history":[],"stall":{"sameInstruction":0,"auxFailures":0,"consecutiveFaults":0},
        "retryAt":null,"retryCategory":null,"evaluating":false,"pausedBy":null
    })
}

fn action(
    state: &Value,
    work: &Value,
    body: &Value,
    id: &str,
    at: i64,
) -> Result<(u16, Value, Value, Value), String> {
    let keep = |status, response| Ok((status, response, state.clone(), work.clone()));
    let kind = body["action"].as_str().unwrap_or_default();
    let status = state["status"].as_str().unwrap_or_default();
    match kind {
        "start" | "resume" | "update" => {
            if kind != "start" && state.is_null() {
                return keep(409, failure("no_unattended"));
            }
            if (kind == "update" && !matches!(status, "active" | "needs_human"))
                || (kind == "resume"
                    && !matches!(status, "needs_human" | "exhausted" | "stopped" | "error"))
            {
                return keep(409, failure("invalid_state"));
            }
            let fallback = |key: &str| {
                body.get(key)
                    .filter(|value| !value.is_null())
                    .or_else(|| (kind != "start").then(|| &state[key]))
                    .cloned()
                    .unwrap_or_default()
            };
            let config = rule(
                rules::normalize_config,
                json!({
                    "goal":if kind == "resume" {state["goal"].clone()} else {fallback("goal")},
                    "criteria":if kind == "resume" {state["criteria"].clone()} else {fallback("criteria")},
                    "maxDurationMinutes":fallback("maxDurationMinutes")
                }),
            )?;
            if config["ok"] != true {
                return keep(
                    400,
                    failure(config["error"].as_str().unwrap_or("goal_required")),
                );
            }
            let config = &config["config"];
            let started = if kind == "update" {
                state["startedAt"]
                    .as_i64()
                    .filter(|at| *at > 0)
                    .unwrap_or(at)
            } else {
                at
            };
            let deadline = rule(
                rules::arm_deadline,
                json!({"startedAt":started,"now":at,
                "maxDurationMinutes":config["maxDurationMinutes"]}),
            )?;
            let mut next = fresh(config, &deadline, at);
            let mut pending = Value::Null;
            if kind == "update" {
                next = state.clone();
                for key in ["goal", "criteria", "maxDurationMinutes"] {
                    next[key] = config[key].clone();
                }
                next["deadlineAt"] = deadline["deadlineAt"].clone();
                next["updatedAt"] = at.into();
                if ["goal", "criteria", "maxDurationMinutes"]
                    .iter()
                    .all(|key| next[*key] == state[*key])
                {
                    pending = work.clone();
                } else {
                    next["evaluating"] = false.into();
                    if work["kind"] == "evaluate" {
                        pending = json!({"kind":"evaluate","id":id});
                    }
                }
            } else {
                if kind == "resume" {
                    for key in ["rounds", "lastVerdict", "history"] {
                        next[key] = state[key].clone();
                    }
                    if status == "exhausted" {
                        next["rounds"] = 0.into();
                    }
                }
                if kind == "resume" || body["evaluateNow"] != false {
                    pending = json!({"kind":"evaluate","id":id});
                }
            }
            Ok((200, snapshot(&next), next, pending))
        }
        "stop" => {
            if state.is_null() {
                return keep(409, failure("no_unattended"));
            }
            if status == "stopped" {
                return keep(200, snapshot(state));
            }
            let mut next = state.clone();
            next["status"] = "stopped".into();
            next["pausedBy"] = "user".into();
            next["evaluating"] = false.into();
            next["retryAt"] = Value::Null;
            next["retryCategory"] = Value::Null;
            next["updatedAt"] = at.into();
            Ok((200, snapshot(&next), next, Value::Null))
        }
        "clear" => {
            let decision = rule(rules::decide_clear, json!({"status":state["status"]}))?;
            if decision["allowed"] != true {
                return keep(409, failure("invalid_state"));
            }
            Ok((200, snapshot(&Value::Null), Value::Null, Value::Null))
        }
        _ => keep(
            400,
            json!({"ok":false,"error":"bad_action","unattended":state}),
        ),
    }
}

fn fields(record: &js::JsValue) -> (Value, Value) {
    let field = |key| record.get(key).map(js::to_serde).unwrap_or_default();
    (field(STATE), field(WORK))
}

fn save(record: &mut js::JsValue, state: &Value, work: &Value) {
    for (key, value) in [(STATE, state), (WORK, work)] {
        if value.is_null() {
            if let js::JsValue::Object(properties) = record {
                properties
                    .retain(|(name, _)| name.as_units().iter().copied().ne(key.encode_utf16()));
            }
        } else {
            quota_guard::set(record, key, js::from_serde(value));
        }
    }
}

fn notify(app: &App, id: &str, next: &Value) {
    app.native_chat.publish(
        id,
        js::from_serde(&json!({"type":"unattended_state","unattended":next})),
        false,
    );
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UnattendedTerminalOutcome {
    pub phase: &'static str,
    pub classify_state: &'static str,
    pub goal_state: Option<&'static str>,
    pub stamp_achieved: bool,
    pub message: String,
}

/// Map an unattended transition leaving `"active"` (`achieved` / `needs_human`
/// / `stalled` / `exhausted` / `error`) into the `notify` frame + push spec,
/// matching retired `unattended_host/effects.rs::apply`.
pub(crate) fn unattended_terminal_outcome(
    action: Option<&str>,
    next_state: &Value,
    explicit_message: Option<&str>,
) -> Option<UnattendedTerminalOutcome> {
    let kind = action
        .map(str::trim)
        .filter(|s| {
            !s.is_empty()
                && !matches!(
                    *s,
                    "none" | "inject" | "evaluate" | "fault_continue" | "fault_wait"
                )
        })
        .or_else(|| next_state["status"].as_str().map(str::trim))?;
    let (phase, classify_state, goal_state, stamp_achieved, fallback) = match kind {
        "achieved" => ("succeeded", "D", Some("achieved"), true, "目标已达成"),
        "needs_human" => ("waiting", "W", None, false, "需要人工介入"),
        "stalled" => ("waiting", "W", None, false, "无人值守已停滞，需要人工介入"),
        "exhausted" => ("failed", "E", None, false, "已达到最长值守时间"),
        "error" => ("failed", "E", None, false, "无人值守异常停止"),
        _ => return None,
    };
    let last = &next_state["lastVerdict"];
    let message = explicit_message
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            last["humanReason"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            last["reason"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or(fallback)
        .to_owned();
    Some(UnattendedTerminalOutcome {
        phase,
        classify_state,
        goal_state,
        stamp_achieved,
        message,
    })
}

async fn apply_terminal_effects(
    app: &Arc<App>,
    session_id: &str,
    action: Option<&str>,
    explicit_message: Option<&str>,
    next_state: &Value,
) {
    let Some(outcome) = unattended_terminal_outcome(action, next_state, explicit_message) else {
        return;
    };
    if outcome.stamp_achieved {
        if let Err(error) = crate::ws_chat_native::lifecycle::patch_task_state(
            app,
            session_id,
            "set-goal-achieved",
            &Value::Null,
        )
        .await
        {
            eprintln!(
                "[multicc-gateway] unattended goalState=achieved patch skipped ({session_id}): {error}"
            );
        }
    }
    let record = crate::ws_chat_native::lifecycle::read_record(app, session_id)
        .await
        .ok()
        .unwrap_or(Value::Null);
    let dir_id = record["dirId"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let label = record["label"].as_str().unwrap_or("");
    let task_goal = record["taskState"]["goal"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            next_state["goal"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or("");
    let task_id = record["taskState"]["taskId"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let root = app.data_root.clone();
    let short_code = tokio::task::spawn_blocking(move || {
        crate::ws_chat_native::lifecycle::task_short_code(&root, task_id.as_deref())
            .unwrap_or_default()
    })
    .await
    .unwrap_or_default();
    let (notify_js, notify_json) = crate::ws_chat_native::frames::notify_frame(
        outcome.phase,
        task_goal,
        Some(outcome.classify_state),
        outcome.goal_state,
        &short_code,
        Some(&outcome.message),
    );
    app.native_chat.publish(session_id, notify_js, false);
    super::workspace_stream::mirror_notify(app, dir_id.as_deref(), session_id, &notify_json).await;
    let dedup_id = format!(
        "unattended:{}:{}",
        next_state["status"].as_str().unwrap_or(outcome.phase),
        next_state["updatedAt"].as_i64().unwrap_or(0)
    );
    super::web_push::turn_notification_with(
        app,
        &super::web_push::TurnNotificationSpec {
            session_id,
            label,
            classify_state: outcome.classify_state,
            goal_state: outcome.goal_state,
            body: Some(&outcome.message),
            turn_id: Some(&dedup_id),
            error_category: None,
            bypass_cooldown: true,
        },
    );
}

async fn blocking<T: Send + 'static>(
    action: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(action)
        .await
        .map_err(|error| error.to_string())?
}

pub(crate) async fn handle(
    app: &Arc<App>,
    records: &Arc<SessionRecords>,
    ctx: &express::RequestCtx,
    route: Route,
    session: &str,
    body: &Value,
) -> Response<Body> {
    let id = session.to_owned();
    let records = records.clone();
    let request = body.clone();
    let _session = lock(app, session).await;
    let result = blocking(move || {
        let key = id.as_str().into();
        let Some(record) = records.session(&key)? else {
            return Ok((
                404,
                json!({"ok":false,"error":"session_not_found"}),
                None,
                Value::Null,
            ));
        };
        let (state, _) = fields(&record);
        if route == Route::UnattendedGet {
            return Ok((200, snapshot(&state), None, Value::Null));
        }
        if ["aux", "gateway"]
            .into_iter()
            .any(|kind| record.get("type") == Some(&js::JsValue::from(kind)))
        {
            return Ok((
                400,
                json!({"ok":false,"error":"not_a_chat_session"}),
                None,
                Value::Null,
            ));
        }
        let id = random_uuid_v4().map_err(|error| error.to_string())?;
        records.mutate("unattended_action", |tables| {
            let record = tables.sessions.get_mut(&key).ok_or("session_not_found")?;
            let (state, work) = fields(record);
            let (status, response, next, pending) = action(&state, &work, &request, &id, now())?;
            save(record, &next, &pending);
            let publish = (next != state).then_some(next);
            let cancel = if work != pending && work["kind"] == "evaluate" {
                work["id"].clone()
            } else {
                Value::Null
            };
            Ok((status, response, publish, cancel))
        })
    })
    .await;
    match result {
        Ok((status, result, next, cancel)) => {
            if let Some(next) = next {
                notify(app, session, &next);
            }
            cancel_aux(app, &cancel).await;
            express::json(ctx, status, &result, &[])
        }
        Err(_) => express::json(ctx, 500, &failure("persist_failed"), &[]),
    }
}

async fn cancel_aux(app: &App, id: &Value) {
    if let (Some(aux), Some(id)) = (app.aux_jobs.get(), id.as_str()) {
        let _ = aux.cancel(id).await;
    }
}

async fn lock(
    app: &App,
    session: &str,
) -> (
    tokio::sync::OwnedMutexGuard<()>,
    Arc<super::cron_runtime::Execution>,
) {
    let execution = app
        .cron_execution
        .for_rule(&format!("\0unattended:{session}"))
        .await;
    let guard = execution.lock.clone().lock_owned().await;
    (guard, execution)
}

pub(crate) async fn chat_state(
    records: &Arc<SessionRecords>,
    session: &str,
) -> Result<Value, String> {
    current(records, session).await.map(|(state, _)| state)
}

/// Pause active unattended supervision when a human explicitly takes over via
/// queue insertion (`insert_queued` -> `pausedBy: "input"`), clearing any armed
/// fault-backoff `retryAt` so `scheduleClaimChat` can immediately run the user
/// entry even when no turn was actively running at insertion time.
pub(crate) async fn pause_on_user_takeover(app: &App, session: &str, paused_by: &'static str) {
    let Ok(records) = app.session_records() else {
        return;
    };
    let _session = lock(app, session).await;
    let id = session.to_owned();
    let changed = blocking(move || {
        let key = id.as_str().into();
        records.mutate("unattended_action", |tables| {
            let Some(record) = tables.sessions.get_mut(&key) else {
                return Ok(None);
            };
            let (state, work) = fields(record);
            if state["status"] != "active" {
                return Ok(None);
            }
            let mut next = state.clone();
            next["status"] = "stopped".into();
            next["pausedBy"] = paused_by.into();
            next["evaluating"] = false.into();
            next["retryAt"] = Value::Null;
            next["retryCategory"] = Value::Null;
            next["updatedAt"] = now().into();
            let cancel = if work["kind"] == "evaluate" {
                work["id"].clone()
            } else {
                Value::Null
            };
            save(record, &next, &Value::Null);
            Ok(Some((next, cancel)))
        })
    })
    .await;
    if let Ok(Some((next, cancel))) = changed {
        notify(app, session, &next);
        cancel_aux(app, &cancel).await;
    }
}

/// Call after the turn's output and result are durable and its session mutex is released.
pub(crate) async fn turn_ended(
    app: &Arc<App>,
    records: &Arc<SessionRecords>,
    session: &str,
    mut facts: Value,
) -> Result<(), String> {
    let _session = lock(app, session).await;
    if chat_state(records, session).await?["status"] != "active" {
        return Ok(());
    }
    if facts["kind"] == "settle" {
        let queue = app
            .orchestration
            .request("schedulerQueue", json!({"sessionId":session,"at":now()}))
            .await?;
        facts["backlogPending"] = queue["queued"]
            .as_array()
            .is_some_and(|items| !items.is_empty())
            .into();
    }
    let records = records.clone();
    let id = session.to_owned();
    let changed = blocking(move || {
        let key = id.as_str().into();
        records.mutate("unattended_turn_end", |tables| {
            let Some(record) = tables.sessions.get_mut(&key) else { return Ok(None) };
            let (state, work) = fields(record);
            if state["status"] != "active" { return Ok(None); }
            facts["state"] = state.clone();
            facts["now"] = now().into();
            let decision = rule(rules::decide_turn_end, facts.clone())?;
            let Some(next) = decision.get("nextState").filter(|state| state.is_object()) else { return Ok(None) };
            // Every handled state write persists `lastSettleAt` (see
            // docs/unattended-mode.md). The Node-era writer was dropped in the
            // Rust migration, which left `fault_orphan` in `select_queued`
            // dead: with no settle timestamp an E letter could never age past
            // FAULT_FIFO_GRACE_MS into the ordinary FIFO, so a fault without a
            // scheduled retry wedged the queue until a human stopped
            // unattended mode.
            let mut next = next.clone();
            if next["status"] == "active" {
                next["lastSettleAt"] = facts["now"].clone();
            }
            let pending = if next["status"] != "active" || !next["retryAt"].is_null()
                || decision["reason"] == "handoff_accepted" {
                Value::Null
            } else if decision["action"] == "fault_continue" {
                json!({"kind":"deliver","id":random_uuid_v4().map_err(|error| error.to_string())?,
                    "message":decision["message"],"recovery":true})
            } else if decision["action"] == "evaluate" || decision["reason"] == "backlog_pending" {
                json!({"kind":"evaluate","id":random_uuid_v4().map_err(|error| error.to_string())?,
                    "turnId":facts["turnId"],"taskId":facts["taskId"],"anchorMessageId":facts["anchorMessageId"]})
            } else {
                work.clone()
            };
            let cancelled = if work != pending && work["kind"] == "evaluate" { work["id"].clone() } else { Value::Null };
            let action = decision["action"].as_str().map(str::to_owned);
            let message = decision["message"].as_str().map(str::to_owned);
            save(record, &next, &pending);
            Ok(Some((next.clone(), cancelled, action, message)))
        })
    }).await?;
    drop(_session);
    if let Some((next, cancel, action, message)) = changed {
        notify(app, session, &next);
        cancel_aux(app, &cancel).await;
        if next["status"] != "active" {
            apply_terminal_effects(app, session, action.as_deref(), message.as_deref(), &next)
                .await;
        }
    }
    Ok(())
}

async fn current(records: &Arc<SessionRecords>, id: &str) -> Result<(Value, Value), String> {
    let (records, key) = (records.clone(), id.to_owned().into());
    blocking(move || {
        Ok(records
            .session(&key)?
            .as_ref()
            .map(fields)
            .unwrap_or_default())
    })
    .await
}

/// Update only the evaluation or continuation that is still current.
async fn replace(
    app: &App,
    records: &Arc<SessionRecords>,
    id: &str,
    before: (Value, Value),
    next: (Value, Value),
) -> Result<bool, String> {
    let (records, key) = (records.clone(), id.to_owned().into());
    let committed = {
        let next = next.clone();
        blocking(move || {
            records.mutate("unattended_advance", |tables| {
                let Some(record) = tables.sessions.get_mut(&key) else {
                    return Ok(false);
                };
                if fields(record) != before {
                    return Ok(false);
                }
                save(record, &next.0, &next.1);
                Ok(true)
            })
        })
        .await?
    };
    if committed {
        notify(app, id, &next.0);
    }
    Ok(committed)
}

async fn facts(app: &App, id: &str) -> Result<(bool, bool, Value, Value), String> {
    let scheduler = app
        .orchestration
        .request("schedulerQueue", json!({"sessionId":id,"at":now()}))
        .await?;
    let backlog = scheduler["queued"]
        .as_array()
        .is_some_and(|q| !q.is_empty());
    let root = app.data_root.clone();
    let id = id.to_owned();
    let (active, pending, category) = blocking(move || {
        let snap = multicc_core::orchestration_store::chat_question_snapshot(
            &root.join("orchestration.sqlite"),
            &id,
        )?
        .unwrap_or_default();
        let parse = |key: &str| {
            snap[key]
                .as_str()
                .and_then(|text| serde_json::from_str::<Value>(text).ok())
                .unwrap_or_default()
        };
        Ok((
            !parse("activeTurnJson")["_activeTurn"].is_null(),
            parse("pendingQuestionJson"),
            parse("categoryJson"),
        ))
    })
    .await?;
    let pending = if pending["resolved"] == true || pending["requestId"].is_null() {
        Value::Null
    } else {
        pending
    };
    Ok((
        active || !scheduler["active"].is_null(),
        backlog,
        pending,
        category,
    ))
}

fn question_identity(question: &Value) -> Option<(&str, &str)> {
    let request_id = question["requestId"]
        .as_str()
        .filter(|id| !id.trim().is_empty())?;
    let turn_id = question["turnId"]
        .as_str()
        .filter(|id| !id.trim().is_empty())?;
    Some((request_id, turn_id))
}

async fn evaluate(
    app: &Arc<App>,
    records: &Arc<SessionRecords>,
    id: &str,
    state: Value,
    work: Value,
) -> Result<(), String> {
    let (busy, backlog, question, category) = facts(app, id).await?;
    if !question.is_null() && question_identity(&question).is_none() {
        return Ok(());
    }
    let identity = json!({"requestId":question["requestId"],"turnId":question["turnId"]});
    if state["evaluating"] == true && work.get("questionIdentity") != Some(&identity) {
        let _session = lock(app, id).await;
        let mut next = state.clone();
        next["evaluating"] = false.into();
        let mut refresh = work.clone();
        refresh["id"] = random_uuid_v4().map_err(|error| error.to_string())?.into();
        if replace(app, records, id, (state, work.clone()), (next, refresh)).await? {
            cancel_aux(app, &work["id"]).await;
        }
        return Ok(());
    }
    if rule(
        rules::defer_evaluation,
        json!({"busy":busy,"backlogPending":backlog,
        "pendingQuestion":question,"classifyState":category["classifyState"]}),
    )? == true
    {
        return Ok(());
    }
    let path = chat_history_file::transcript_path(&app.data_root.join("chat_history"), id);
    let (recent, last) = blocking(move || {
        let mut recent = std::collections::VecDeque::new();
        let mut last = String::new();
        chat_history_file::visit_transcript(&path, |row| {
            let row = js::to_serde(&row);
            if !matches!(row["role"].as_str(), Some("user" | "assistant")) {
                return;
            }
            if let Some(content) = row["content"].as_str().filter(|s| !s.trim().is_empty()) {
                let content = String::from_utf16_lossy(
                    &content.encode_utf16().take(8000).collect::<Vec<_>>(),
                );
                if row["role"] == "assistant" {
                    last = content.clone();
                }
                if recent.len() == 8 {
                    recent.pop_front();
                }
                recent.push_back(json!({"role":row["role"],"content":content}));
            }
        })
        .map_err(|error| error.to_string())?;
        Ok((recent, last))
    })
    .await?;
    let mut evaluating = state.clone();
    evaluating["evaluating"] = true.into();
    let mut claimed_work = work.clone();
    claimed_work["questionIdentity"] = identity;
    let input = json!({
        "goal":state["goal"],"criteria":state["criteria"],"rounds":state["rounds"],
        "maxDurationMinutes":state["maxDurationMinutes"],"history":state["history"],
        "lastOutput":last,"recent":recent,"pendingQuestion":question,"classifyState":category["classifyState"]
    });
    let built = rule(rules::build_verdict_prompt, input)?;
    let prompt = built["prompt"]
        .as_str()
        .ok_or("unattended verdict prompt missing")?;
    let aux = app.aux_jobs.get().ok_or("Aux queue unavailable")?;
    let job = json!({"id":work["id"],"type":"unattended_verdict","prompt":prompt,"meta":{
        "sessionName":id,"unattended":true,"turnId":work["turnId"],"taskId":work["taskId"],"anchorMessageId":work["anchorMessageId"]
    }});
    let job_id = {
        let _session = lock(app, id).await;
        if last.is_empty() && state["evaluating"] != true {
            let mut next = state.clone();
            next["evaluating"] = false.into();
            replace(app, records, id, (state, work), (next, Value::Null)).await?;
            return Ok(());
        }
        if !replace(
            app,
            records,
            id,
            (state, work.clone()),
            (evaluating.clone(), claimed_work.clone()),
        )
        .await?
        {
            return Ok(());
        }
        aux.enqueue(&job, true, true).await?
    };
    let remaining = evaluating["deadlineAt"]
        .as_i64()
        .unwrap_or(i64::MAX)
        .saturating_sub(now());
    let reply = match tokio::time::timeout(
        std::time::Duration::from_millis(remaining.clamp(0, 86_400_000) as u64),
        aux.wait(&job_id),
    )
    .await
    {
        Ok(result) => result?,
        Err(_) => {
            aux.cancel(&job_id).await?;
            return Ok(());
        }
    };
    let verdict: Value = serde_json::from_str(&rules::parse_verdict(
        reply["result"].as_str().unwrap_or_default(),
    )?)
    .map_err(|error| error.to_string())?;
    let _session = lock(app, id).await;
    let (busy, backlog, pending, _) = facts(app, id).await?;
    let blocked = busy
        || (backlog && pending.is_null())
        || question["requestId"] != pending["requestId"]
        || question["turnId"] != pending["turnId"];
    let decision = rule(
        rules::decide,
        json!({"state":evaluating,"verdict":verdict,
        "parseError":reply["error"],"evaluation":{"pendingQuestion":question,"classifyState":category["classifyState"]},"now":now(),"workPending":blocked}),
    )?;
    let mut next = decision["nextState"].clone();
    next["evaluating"] = false.into();
    let pending = if blocked {
        json!({"kind":"evaluate","id":random_uuid_v4().map_err(|error| error.to_string())?})
    } else if decision["action"] == "inject" {
        let question_turn = decision["pendingQuestionId"].as_str().and_then(|id| {
            question_identity(&question)
                .filter(|(request_id, _)| *request_id == id)
                .map(|(_, turn_id)| turn_id)
        });
        json!({"kind":"deliver","id":work["id"],"message":decision["message"],
            "answer":decision["answer"],"requestId":decision["pendingQuestionId"],
            "turnId":question_turn,"recovery":decision["recovery"]})
    } else {
        Value::Null
    };
    let committed = replace(
        app,
        records,
        id,
        (evaluating, claimed_work),
        (next.clone(), pending),
    )
    .await?;
    drop(_session);
    if committed && !blocked {
        apply_terminal_effects(
            app,
            id,
            decision["action"].as_str(),
            decision["message"].as_str(),
            &next,
        )
        .await;
    }
    Ok(())
}

async fn advance(app: &Arc<App>, records: &Arc<SessionRecords>, id: &str) -> Result<(), String> {
    let (state, work) = current(records, id).await?;
    if state["status"] != "active" {
        return Ok(());
    }
    let at = now();
    let retry = state["retryAt"].as_i64();
    let expired = rule(
        rules::deadline_expired,
        json!({"deadlineAt":state["deadlineAt"],"now":at}),
    )?["expired"]
        == true;
    if expired {
        let _session = lock(app, id).await;
        let mut next = state.clone();
        next["status"] = "exhausted".into();
        next["updatedAt"] = at.into();
        next["evaluating"] = false.into();
        next["retryAt"] = Value::Null;
        next["retryCategory"] = Value::Null;
        next["pausedBy"] = Value::Null;
        let reason = format!("{} 已达到最长值守时间", rules::UNATTENDED_TAG);
        next["lastVerdict"] = json!({"verdict":"needs_human","reason":"已达到最长值守时间",
            "nextInstruction":"","humanReason":reason,"at":at});
        let committed = replace(
            app,
            records,
            id,
            (state, work.clone()),
            (next.clone(), Value::Null),
        )
        .await?;
        drop(_session);
        if committed {
            cancel_aux(app, &work["id"]).await;
            apply_terminal_effects(app, id, Some("exhausted"), Some(&reason), &next).await;
        }
    } else if work["kind"] == "evaluate" {
        evaluate(app, records, id, state, work).await?;
    } else if work["kind"] == "deliver" || retry.is_some_and(|retry| retry <= at) {
        let _session = lock(app, id).await;
        if current(records, id).await? != (state.clone(), work.clone()) {
            return Ok(());
        }
        let (busy, backlog, pending, _) = facts(app, id).await?;
        if busy
            || (backlog
                && work["requestId"].is_null()
                && retry.is_none()
                && work["recovery"] != true)
        {
            return Ok(());
        }
        let timer_recovery = work["kind"] != "deliver";
        let is_recovery = timer_recovery || work["recovery"] == true;
        let client = if timer_recovery {
            format!(
                "unattended-recovery:{}:{}",
                state["startedAt"], state["retryAt"]
            )
        } else {
            let work_id = work["id"]
                .as_str()
                .ok_or("missing unattended delivery identity")?;
            if is_recovery {
                format!("unattended-recovery:{work_id}")
            } else {
                format!("unattended:{work_id}")
            }
        };
        let mut body = if timer_recovery {
            json!({"intent":"work","text":format!("{} {}", rules::UNATTENDED_TAG, rules::fault_instruction())})
        } else if let Some((request_id, turn_id)) = question_identity(&pending)
            .filter(|identity| question_identity(&work) == Some(*identity))
        {
            json!({"intent":"answer","text":work["answer"],"requestId":request_id,"turnId":turn_id})
        } else if pending.is_null() && work["requestId"].is_null() {
            json!({"intent":"work","text":work["message"]})
        } else {
            let refresh = json!({"kind":"evaluate","id":random_uuid_v4().map_err(|error| error.to_string())?});
            replace(app, records, id, (state.clone(), work), (state, refresh)).await?;
            return Ok(());
        };
        body["clientMsgId"] = client.into();
        let (root, session) = (app.data_root.clone(), id.to_owned());
        let task = blocking(move || {
            TaskStore::open(
                root.join("task-shells.sqlite")
                    .to_str()
                    .ok_or("invalid task store path")?,
            )?
            .chat_task_for_session(&session)
        })
        .await?;
        let task_id = task["id"]
            .as_str()
            .ok_or("unattended task binding unavailable")?;
        let result =
            crate::ws_chat_native::shell_system_delivery(app, task_id, body, "unattended").await?;
        if result["ok"] != true {
            return Err("unattended continuation was refused".into());
        }
        let mut next = state.clone();
        next["retryAt"] = Value::Null;
        next["retryCategory"] = Value::Null;
        replace(app, records, id, (state, work), (next, Value::Null)).await?;
    }
    Ok(())
}

fn active_sessions(tables: &multicc_core::session_records::RecordTables) -> Vec<String> {
    tables
        .sessions
        .automation_candidates()
        .filter(|row| {
            matches!(row.get(STATE).and_then(|state| state.get("status")),
                Some(js::JsValue::String(status)) if status == "active")
        })
        .filter_map(|row| match row.get("id") {
            Some(js::JsValue::String(id)) => Some(id.to_string_lossy()),
            _ => None,
        })
        .collect()
}

/// Run once after the shared scheduler and background-delivery recovery.
pub(crate) async fn recover(app: &Arc<App>, records: &Arc<SessionRecords>) -> Result<(), String> {
    let owner = records.clone();
    let sessions = blocking(move || owner.read(active_sessions)).await?;
    for id in sessions {
        let (state, work) = current(records, &id).await?;
        let at = now();
        let mut next = state.clone();
        next.as_object_mut()
            .ok_or("invalid unattended state")?
            .shift_remove("maxRounds");
        let expiry = state["deadlineAt"].as_i64().filter(|n| *n > 0);
        if expiry.is_none() {
            next["maxDurationMinutes"] = rules::MAX_DURATION_DEFAULT.into();
            next["startedAt"] = at.into();
            next["deadlineAt"] = (at + rules::MAX_DURATION_DEFAULT * rules::MS_PER_MINUTE).into();
        } else if state["startedAt"].as_i64().is_none_or(|n| n <= 0) {
            next["startedAt"] = state["updatedAt"]
                .as_i64()
                .filter(|n| *n > 0)
                .unwrap_or(at)
                .into();
        }
        let mut pending = work.clone();
        if work.is_null() {
            next["evaluating"] = false.into();
            let (busy, queued, _, category) = facts(app, &id).await?;
            let recover = rule(
                rules::boot_recover,
                json!({"state":next,"now":at,
                "classifyState":category["classifyState"],"runActive":busy,"queued":queued}),
            )?;
            if recover["recover"] == true {
                let decision = rule(rules::decide_fault, json!({"state":next,"now":at}))?;
                if decision["action"] == "fault_continue" {
                    pending = json!({"kind":"deliver","id":random_uuid_v4().map_err(|error| error.to_string())?,
                        "message":decision["message"],"recovery":true});
                }
                next = decision["nextState"].clone();
            } else if state["evaluating"] == true {
                pending = json!({"kind":"evaluate","id":random_uuid_v4().map_err(|error| error.to_string())?});
            }
        }
        if next != state || pending != work {
            let _session = lock(app, &id).await;
            let committed =
                replace(app, records, &id, (state, work), (next.clone(), pending)).await?;
            drop(_session);
            if committed && next["status"] != "active" {
                apply_terminal_effects(app, &id, None, None, &next).await;
            }
        }
    }
    Ok(())
}

/// Run inside the standalone scheduler's worker set. The same owner is reused on boot.
pub(crate) async fn sweep(app: Arc<App>, records: Arc<SessionRecords>) -> Result<(), String> {
    let owner = records.clone();
    let sessions = blocking(move || owner.read(active_sessions)).await?;
    stream::iter(sessions)
        .for_each_concurrent(4, |id| {
            let (app, records) = (&app, &records);
            async move {
                if advance(app, records, &id).await.is_err() {
                    eprintln!("[multicc-gateway] could not advance unattended session");
                }
            }
        })
        .await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sweep_only_visits_sessions_with_active_supervision() {
        let mut tables = multicc_core::session_records::RecordTables::default();
        for row in [
            json!({"id":"a","unattended":{"status":"active"}}),
            json!({"id":"b","unattended":{"status":"stopped"}}),
            json!({"id":"c","_nativeUnattendedWork":{"status":"active"}}),
            json!({"id":"d"}),
        ] {
            tables.sessions.insert(js::from_serde(&row)).unwrap();
        }
        assert_eq!(active_sessions(&tables), ["a"]);
    }

    #[test]
    fn unattended_terminal_outcome_maps_completion_and_fallback_states() {
        let achieved = unattended_terminal_outcome(
            Some("achieved"),
            &json!({"status": "achieved", "lastVerdict": {"reason": "所有测试通过"}}),
            None,
        )
        .expect("achieved outcome");
        assert_eq!(achieved.phase, "succeeded");
        assert_eq!(achieved.classify_state, "D");
        assert_eq!(achieved.goal_state, Some("achieved"));
        assert!(achieved.stamp_achieved);
        assert_eq!(achieved.message, "所有测试通过");

        let needs_human = unattended_terminal_outcome(
            Some("needs_human"),
            &json!({"status": "needs_human", "lastVerdict": {"humanReason": "需要输入密钥"}}),
            None,
        )
        .expect("needs_human outcome");
        assert_eq!(needs_human.phase, "waiting");
        assert_eq!(needs_human.classify_state, "W");
        assert_eq!(needs_human.goal_state, None);
        assert!(!needs_human.stamp_achieved);
        assert_eq!(needs_human.message, "需要输入密钥");

        let stalled = unattended_terminal_outcome(
            Some("stalled"),
            &json!({"status": "needs_human", "lastVerdict": {}}),
            Some("连续停滞"),
        )
        .expect("stalled outcome");
        assert_eq!(stalled.phase, "waiting");
        assert_eq!(stalled.classify_state, "W");
        assert_eq!(stalled.message, "连续停滞");

        let exhausted = unattended_terminal_outcome(
            Some("exhausted"),
            &json!({"status": "exhausted", "lastVerdict": {}}),
            None,
        )
        .expect("exhausted outcome");
        assert_eq!(exhausted.phase, "failed");
        assert_eq!(exhausted.classify_state, "E");
        assert_eq!(exhausted.message, "已达到最长值守时间");

        let error = unattended_terminal_outcome(
            Some("error"),
            &json!({"status": "error", "lastVerdict": {"reason": "aux failed"}}),
            None,
        )
        .expect("error outcome");
        assert_eq!(error.phase, "failed");
        assert_eq!(error.classify_state, "E");
        assert_eq!(error.message, "aux failed");

        assert!(
            unattended_terminal_outcome(Some("inject"), &json!({"status": "active"}), None,)
                .is_none()
        );
        assert!(
            unattended_terminal_outcome(Some("pause"), &json!({"status": "stopped"}), None,)
                .is_none()
        );
    }
}

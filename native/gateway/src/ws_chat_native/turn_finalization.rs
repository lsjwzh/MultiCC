//! Turn streaming observation, assistant persistence, and end-of-turn
//! settlement for `ws_chat_native`.
//!
//! Extracted from `ws_chat_native.rs` to isolate the multi-step turn
//! finalization pipeline (`finish`) into explicit, auditable stages and pure
//! decision helpers:
//! 1. `settle_outcome`: persist assistant output, publish usage/result or
//!    provider-failure frames, consume context checkpoint rotation, and compute
//!    prompt-ledger / context-usage updates.
//! 2. `transition_question_owner`: execute `finishNative` against the
//!    orchestration owner and check for an open pending user question.
//! 3. `persist_task_state_and_board`: update `sessions.db` `taskState`, emit
//!    standalone state-change events, enqueue memory distillation on
//!    `task.achieved`, sync `task_board`, and refresh Air.
//! 4. `emit_route_and_notify`: publish route-attempt finalization event and
//!    workspace-mirrored notify frame.
//! 5. `dispatch_post_turn_effects`: mark standalone completion, trigger
//!    asynchronous Aux turn classification & memory review, notify search
//!    index, dispatch Web Push notifications, clear replay buffer, emit
//!    `stream_end`, and build unattended settlement facts.

use std::sync::Arc;

use multicc_core::{
    api_contract, auth_runtime, chat_turn_host,
    js::{self, JsString, JsValue as V},
    quota_guard,
};
use serde_json::{json, Value};
use tokio::sync::Mutex;

use crate::app::App;

use super::{
    error_frame, first_tasks, frames, history, is_role, lifecycle, metadata, new_id, optional_text,
    prompt_assembly, provider, question, save_row, shell, store, usage, value, Active, Host,
    Session, MAX_OUTPUT_BYTES,
};

#[derive(Clone)]
pub(super) struct TurnEnd {
    pub(super) id: String,
    pub(super) attempt: String,
    pub(super) phase: &'static str,
    pub(super) awaiting: Option<String>,
    pub(super) text: String,
    pub(super) stopped: bool,
    pub(super) parked: bool,
    pub(super) usage_durable: bool,
    pub(super) unattended: Option<Value>,
    /// Structured failure facts of a failed turn: `{message, apiError}`. A
    /// dispatched turn carries these into its receipt so the Master sees the
    /// real upstream cause (429, overloaded, model not found) instead of a
    /// generic "no receipt" placeholder.
    pub(super) failure: Option<Value>,
}

impl TurnEnd {
    pub(super) async fn report_unattended(&self, app: &Arc<App>, id: &str) {
        let Some(facts) = self
            .unattended
            .clone()
            .filter(|_| self.stopped || self.parked)
        else {
            return;
        };
        report_unattended(app, id, facts).await;
    }
}

pub(super) async fn report_unattended(app: &Arc<App>, id: &str, facts: Value) {
    let result = async {
        let records = app.session_records()?;
        crate::app::unattended_runtime::turn_ended(app, &records, id, facts).await
    }
    .await;
    if let Err(error) = result {
        eprintln!("[multicc-gateway] unattended turn settlement failed ({id}): {error}");
    }
}

/// Appends `extra` into `text` while capping total length at `MAX_OUTPUT_BYTES`
/// on a valid UTF-8 char boundary.
pub(super) fn append_text(text: &mut String, extra: &str) {
    append_text_with_limit(text, extra, MAX_OUTPUT_BYTES);
}

fn append_text_with_limit(text: &mut String, extra: &str, limit: usize) {
    let mut end = extra.len().min(limit.saturating_sub(text.len()));
    while !extra.is_char_boundary(end) {
        end -= 1;
    }
    text.push_str(&extra[..end]);
}

/// Determines the replay fence reported to clients when a turn ends.
/// Tool invocations take precedence over visible text output.
pub(super) fn classify_replay_fence(has_tools: bool, has_content: bool) -> &'static str {
    if has_tools {
        "tool_intent"
    } else if has_content {
        "visible_output"
    } else {
        "none"
    }
}

/// Returns true only when cancellation was explicitly triggered by a user/control-plane
/// cancel or takeover request (`manual_cancel`, `insert_queued`, `force_insert`,
/// `new_user_message`), as opposed to server shutdown (`shutdown`) or an
/// unexpected upstream/CLI interruption (`None`).
pub(super) fn is_user_manual_cancel(cancel_source: Option<&str>) -> bool {
    matches!(
        cancel_source,
        Some("manual_cancel" | "insert_queued" | "force_insert" | "new_user_message")
    )
}

/// Maps `turn.cancel_source` to the persisted `taskState.cancelReason`.
pub(super) fn cancel_reason_for_source(cancel_source: Option<&str>) -> &'static str {
    match cancel_source {
        Some("manual_cancel" | "insert_queued" | "force_insert" | "new_user_message") => {
            "user_cancelled"
        }
        Some("shutdown") => "server_restart",
        Some(other) if !other.trim().is_empty() => "interrupted",
        _ => "provider_cancelled",
    }
}

/// Maps the settled `(phase, has_open_question, cancel_source)` tuple to
/// `(classifyState, runState)` written into `taskState` and synced to `task_board`.
/// Only explicit manual cancellations settle to `runState = "idle"`; non-user
/// interruptions (server restart, upstream/CLI cancel) settle to `"error"`.
pub(super) fn classify_and_run_state(
    phase: &str,
    has_open_question: bool,
    cancel_source: Option<&str>,
) -> (&'static str, &'static str) {
    let classify_state = if has_open_question || phase == "waiting" {
        "W"
    } else if phase == "failed" || phase == "released" {
        "E"
    } else {
        "D"
    };
    let run_state = if has_open_question || phase == "waiting" {
        "waiting"
    } else if phase == "failed" {
        "error"
    } else if phase == "released" {
        if is_user_manual_cancel(cancel_source) {
            "idle"
        } else {
            "error"
        }
    } else {
        "succeeded"
    };
    (classify_state, run_state)
}

/// Resolves the effective notification `(phase, classify_state)` after taking
/// any pending user question into account.
pub(super) fn resolve_effective_phase(
    phase: &'static str,
    has_open_question: bool,
) -> (&'static str, &'static str) {
    let effective_phase = if has_open_question && phase == "succeeded" {
        "waiting"
    } else {
        phase
    };
    let effective_classify = match effective_phase {
        "waiting" => "W",
        "failed" | "released" => "E",
        _ => "D",
    };
    (effective_phase, effective_classify)
}

/// Decides whether unattended-mode automation holds Web Push notifications for
/// this turn end so the user isn't paged while unattended mode will follow up.
pub(super) fn is_push_held_by_unattended(
    effective_phase: &str,
    unattended_active: bool,
    has_open_question: bool,
    has_assistant_text: bool,
) -> bool {
    match effective_phase {
        "failed" => unattended_active,
        "waiting" => unattended_active && (has_open_question || has_assistant_text),
        _ => unattended_active && has_assistant_text,
    }
}

/// Decides whether to kick off asynchronous Aux goal/phase/goalState
/// classification on a settled chat turn (`D`, or `W` when no goal exists yet).
pub(super) fn should_spawn_turn_classify(
    durable: bool,
    is_system_session: bool,
    session_kind: &str,
    final_classify_state: Option<&str>,
    prior_goal_empty: bool,
) -> bool {
    durable
        && !is_system_session
        && session_kind == "chat"
        && matches!(
            final_classify_state,
            Some("D") | Some("W") if final_classify_state == Some("D") || prior_goal_empty
        )
}

pub(super) struct UnattendedFactsInput<'a> {
    pub(super) durable: bool,
    pub(super) phase: &'a str,
    pub(super) awaiting: Option<&'a str>,
    pub(super) turn_id: &'a str,
    pub(super) task_id: Option<&'a str>,
    pub(super) cancel_source: Option<&'a str>,
    pub(super) api_error: &'a V,
    pub(super) anchor_message_id: Option<String>,
}

/// Builds the unattended-mode settlement payload emitted after the turn ends.
pub(super) fn build_unattended_facts(input: UnattendedFactsInput<'_>) -> Option<Value> {
    input.durable.then(|| {
        let mut facts = match input.phase {
            "succeeded" | "waiting" => {
                json!({"kind": "settle", "settle": if input.awaiting.is_some() { "W" } else { "D" }})
            }
            "released" => json!({"kind": "cancel", "cancelSource": input.cancel_source}),
            _ => json!({
                "kind": "fault",
                "faultCategory": optional_text(input.api_error, "category"),
                "retryScheduled": false,
                "handoffPending": false,
                "retryNotBefore": js::to_serde(&super::property(input.api_error, "retryAt")),
            }),
        };
        facts["turnId"] = json!(input.turn_id);
        facts["taskId"] = json!(input.task_id);
        facts["anchorMessageId"] = json!(input.anchor_message_id);
        facts
    })
}

pub(super) async fn observe(
    host: &Host,
    id: &str,
    session: &Mutex<Session>,
    turn_id: &str,
    mut event: Value,
) {
    let mut state = session.lock().await;
    let Some(turn) = state
        .active
        .as_mut()
        .filter(|turn| turn.id == turn_id && turn.cancel.is_some())
    else {
        return;
    };
    let now = auth_runtime::now_ms();
    if let Some(timeline) = &mut turn.timeline {
        timeline.observe_claude_assistant_blocks(&event, now);
        timeline.observe_claude_json(&event, now);
    }
    let live_progress = turn.live_trace.observe(&event, now);
    if event["type"].as_str() == Some("command_output") {
        if let Some(progress) = live_progress {
            host.publish(id, turn.attempt_frame(value(progress)), false);
        }
        return;
    }
    match event["type"].as_str() {
        Some("system") if event["subtype"] == "init" => return,
        Some("assistant") => {
            let is_error = event["is_api_error_message"] == true
                || event["isApiErrorMessage"] == true
                || (event["error"].is_string() && event["message"]["model"] == "<synthetic>");
            if !is_error && store::text(&turn.route.scope, "cli").starts_with("claude") {
                turn.observed_roles.observe(&event);
            }
            let Some(blocks) = event["message"]["content"].as_array_mut() else {
                return;
            };
            if is_error {
                turn.error = Some(
                    blocks
                        .iter()
                        .filter_map(|block| block["text"].as_str())
                        .collect::<String>(),
                );
                return;
            }
            let mut saw_output = false;
            let mut saw_text = false;
            for block in blocks.iter() {
                match block["type"].as_str() {
                    Some("text") => {
                        let chunk = block["text"].as_str().unwrap_or("");
                        if !chunk.is_empty() {
                            saw_output = true;
                            saw_text = true;
                        }
                        append_text(&mut turn.content, chunk)
                    }
                    Some("tool_use") => {
                        saw_output = true;
                        let block_id = block["id"].as_str().unwrap_or("");
                        if let Some(existing) = (!block_id.is_empty())
                            .then(|| {
                                turn.tools
                                    .iter_mut()
                                    .find(|entry| entry["id"].as_str() == Some(block_id))
                            })
                            .flatten()
                        {
                            let old_bytes = existing.to_string().len();
                            let mut updated = existing.clone();
                            updated["input"] = block["input"].clone();
                            let new_bytes = updated.to_string().len();
                            let base_bytes = turn.tools_bytes.saturating_sub(old_bytes);
                            if new_bytes <= MAX_OUTPUT_BYTES.saturating_sub(base_bytes) {
                                turn.tools_bytes = base_bytes + new_bytes;
                                *existing = updated;
                            }
                        } else if turn.tools.len() < 128 {
                            let tool = json!({"name":block["name"],"input":block["input"],"id":block["id"],"startedAt":auth_runtime::now_ms()});
                            let bytes = tool.to_string().len();
                            if bytes <= MAX_OUTPUT_BYTES.saturating_sub(turn.tools_bytes) {
                                turn.tools_bytes += bytes;
                                turn.tools.push(tool);
                            }
                        }
                    }
                    _ => {}
                }
            }
            if saw_output {
                turn.error = None;
            }
            if !saw_text && !turn.delta.is_empty() {
                let delta = std::mem::take(&mut turn.delta);
                append_text(&mut turn.content, &delta);
            } else {
                turn.delta.clear();
            }
            blocks.retain(|block| block["type"] != "text");
            if !turn.content.is_empty() {
                blocks.insert(0, json!({"type":"text","text":turn.content}));
            }
            event["message"]["textSnapshot"] = Value::Bool(true);
        }
        Some("stream_event") => {
            if store::text(&turn.route.scope, "cli").starts_with("claude") {
                turn.observed_roles.observe_stream_event(&event);
            }
            if event["event"]["delta"]["type"] == "text_delta" {
                let delta_text = event["event"]["delta"]["text"].as_str().unwrap_or("");
                if !delta_text.is_empty() {
                    turn.error = None;
                }
                let previous = turn.delta.len();
                append_text(&mut turn.delta, delta_text);
                if let Some(progress) = &turn.remote_progress {
                    progress.text_delta(turn_id, &turn.delta[previous..]);
                }
            }
        }
        Some("user") => {
            if let Some(blocks) = event["message"]["content"].as_array() {
                for block in blocks {
                    if block["type"].as_str() != Some("tool_result") {
                        continue;
                    }
                    let Some(tool_id) = block["tool_use_id"].as_str().filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    if let Some(existing) = turn
                        .tools
                        .iter_mut()
                        .find(|entry| entry["id"].as_str() == Some(tool_id))
                    {
                        existing["endedAt"] = json!(now);
                        existing["is_error"] = Value::Bool(block["is_error"] == true);
                        let text = match &block["content"] {
                            Value::String(s) => s.clone(),
                            Value::Array(items) => items
                                .iter()
                                .filter_map(|item| item["text"].as_str())
                                .collect::<Vec<_>>()
                                .join("\n"),
                            other if !other.is_null() => other.to_string(),
                            _ => String::new(),
                        };
                        let mut preview = text;
                        if preview.len() > 2048 {
                            let mut end = 2048;
                            while !preview.is_char_boundary(end) {
                                end -= 1;
                            }
                            preview.truncate(end);
                        }
                        if existing.get("result").is_none()
                            && preview.len() <= MAX_OUTPUT_BYTES.saturating_sub(turn.tools_bytes)
                        {
                            turn.tools_bytes += preview.len();
                            existing["result"] = Value::String(preview);
                        }
                    }
                }
            }
        }
        Some(_) => {}
        None => return,
    }
    host.publish(id, turn.attempt_frame(value(event)), true);
    if let Some(progress) = live_progress {
        host.publish(id, turn.attempt_frame(value(progress)), false);
    }
}

struct OutcomeSettlement {
    phase: &'static str,
    api_error: V,
    /// `{message, apiError}` for a failed turn; `None` otherwise.
    failure: Option<Value>,
    durable: bool,
    completed_context_usage: Option<multicc_core::auto_context_rollover::LastContextUsage>,
    completed_ledger_update: Option<(
        Option<multicc_core::prompt_ledger::ThreadPromptLedger>,
        bool,
    )>,
}

struct NotifySummary {
    effective_phase: &'static str,
    effective_classify: &'static str,
    goal: String,
    error_notice: Option<String>,
}

/// Settles the active turn on `session`: persists assistant output, updates
/// orchestration/question/task state, emits route & notification frames, runs
/// post-turn side effects (classification, memory, search, Web Push), and
/// returns `(phase, awaiting_request_id, assistant_content, unattended_facts,
/// failure_facts)`.
pub(super) async fn finish(
    app: &Arc<App>,
    id: &str,
    session: &Mutex<Session>,
    turn_id: &str,
    outcome: chat_turn_host::Outcome,
) -> (
    &'static str,
    Option<String>,
    String,
    Option<Value>,
    Option<Value>,
) {
    use chat_turn_host::Outcome;
    let host = &app.native_chat;
    let mut state = session.lock().await;
    if !state.active.as_ref().is_some_and(|turn| turn.id == turn_id) {
        return ("failed", None, String::new(), None, None);
    }
    state.last_activity = Some(auth_runtime::now_ms() as u64);
    let mut turn = state.active.take().expect("owned turn");
    let codex = store::is_codex(&state.stored.record);
    let outcome = if turn.cancel.is_none() && !matches!(outcome, Outcome::WaitingForUser) {
        Outcome::Cancelled
    } else {
        outcome
    };
    let is_success_result = matches!(
        &outcome,
        Outcome::Result(event) if chat_turn_host::completed_result(event) && turn.error.is_none()
    );
    if store::is_claude(&state.stored.record) && !state.native_started && !is_success_result {
        let native_id = state.stored.native_id.clone();
        if !native_id.is_empty() {
            state.native_started = tokio::task::spawn_blocking(move || {
                multicc_core::missing_resume_recovery::has_native_transcript(&native_id)
            })
            .await
            .unwrap_or(false);
        }
    }
    let mut content = std::mem::take(&mut turn.content);
    append_text(&mut content, &turn.delta);
    let fence = classify_replay_fence(!turn.tools.is_empty(), !content.is_empty());

    // Stage 1: Settle provider outcome, persist assistant message, publish usage/result frames.
    let mut settled = settle_outcome(
        app,
        host,
        id,
        &mut state,
        &mut turn,
        codex,
        fence,
        &mut content,
        outcome,
    )
    .await;

    // Stage 2: Transition orchestration question owner (`finishNative`) and inspect pending question.
    let (phase, awaiting) = match transition_question_owner(
        app,
        id,
        &state.stored.record,
        turn_id,
        &turn,
        settled.phase,
    )
    .await
    {
        Ok(awaiting) => (settled.phase, awaiting),
        Err(error) => {
            host.publish(
                id,
                error_frame("session_work_owner_unavailable", &error),
                false,
            );
            if owner_already_closed_turn(&error) {
                // Orchestration has already settled or moved past this turn
                // (e.g. `turn_not_active` / `writer_lease_stale`). Re-inserting
                // `turn` into `state.active` can never succeed on retry and
                // would permanently wedge the session in `working/in_flight`.
                host.hub.clear_replay(id);
                host.publish(
                    id,
                    turn.attribute(value(json!({"type":"stream_end","turnId":turn_id}))),
                    false,
                );
            } else {
                // Transient owner error: keep `turn` fenced in memory ONLY as
                // `unverified_stop` so the background reconciler / wake path
                // retries finalization instead of leaking `state.active`.
                turn.unverified_stop = true;
                state.active = Some(turn);
            }
            return ("failed", None, content, None, None);
        }
    };

    // Stage 3: Persist session `taskState` / prompt ledger / task board & emit state-change events.
    let is_system_session = matches!(
        store::text(&state.stored.record, "type").as_str(),
        "aux" | "gateway"
    );
    let had_api_error = state
        .stored
        .record
        .get("taskState")
        .is_some_and(|t| js::truthy_opt(t.get("apiError")));
    let prior_goal_empty = state
        .stored
        .record
        .get("taskState")
        .and_then(|t| optional_text(t, "goal"))
        .is_none_or(|g| g.trim().is_empty());

    let final_classify_state = if !is_system_session || turn.task.is_some() || had_api_error {
        let (classify_state, persisted_ok) = persist_task_state_and_board(
            app,
            host,
            id,
            &mut state,
            &turn,
            turn_id,
            phase,
            awaiting.as_deref(),
            &settled.api_error,
            had_api_error,
            settled.completed_context_usage.as_ref(),
            settled.completed_ledger_update.as_ref(),
        )
        .await;
        if !persisted_ok {
            settled.durable = false;
        }
        Some(classify_state)
    } else {
        None
    };

    // Stage 4: Emit route attempt finalization event and workspace-mirrored notify frame.
    let notify = emit_route_and_notify(
        app,
        host,
        id,
        &state,
        &turn,
        codex,
        is_system_session,
        phase,
        awaiting.as_deref(),
        fence,
        &settled.api_error,
    )
    .await;

    // Stage 5: Dispatch post-turn side effects, clear replay, emit `stream_end`, build unattended facts.
    let unattended = dispatch_post_turn_effects(
        app,
        host,
        id,
        &state,
        &turn,
        turn_id,
        phase,
        awaiting.as_deref(),
        &content,
        &settled.api_error,
        settled.durable,
        is_system_session,
        prior_goal_empty,
        final_classify_state,
        &notify,
    )
    .await;

    (
        phase,
        awaiting,
        content,
        unattended,
        settled.failure.clone(),
    )
}

#[allow(clippy::too_many_arguments)]
async fn settle_outcome(
    app: &Arc<App>,
    host: &Host,
    id: &str,
    state: &mut Session,
    turn: &mut Active,
    codex: bool,
    fence: &'static str,
    content: &mut String,
    outcome: chat_turn_host::Outcome,
) -> OutcomeSettlement {
    use chat_turn_host::Outcome;
    let mut api_error = V::Null;
    let mut failure_detail: Option<String> = None;
    let mut durable = true;
    let mut completed_context_usage = None;
    let mut completed_ledger_update = None;

    let phase = match outcome {
        Outcome::Result(event)
            if chat_turn_host::completed_result(&event) && turn.error.is_none() =>
        {
            state.native_started = true;
            let rescued_result_text = if content.is_empty() {
                append_text(content, event["result"].as_str().unwrap_or(""));
                !content.is_empty()
            } else {
                false
            };
            if rescued_result_text {
                host.publish(
                    id,
                    turn.attempt_frame(value(json!({
                        "type": "assistant",
                        "message": {
                            "content": [{"type": "text", "text": &*content}],
                            "textSnapshot": true
                        }
                    }))),
                    false,
                );
            }
            let cost = event
                .get("total_cost_usd")
                .and_then(Value::as_f64)
                .map_or(if codex { V::Null } else { V::Undefined }, V::Number);
            let mut raw_usage = event.get("usage").cloned().unwrap_or_else(|| json!({}));
            if let Some(endpoint) = &turn.route.local_endpoint {
                endpoint.annotate_usage(app, &mut raw_usage).await;
            }
            let (event_usage, cumulative, epoch) = (raw_usage, V::Undefined, V::Undefined);
            let usage = js::from_serde(&event_usage);
            let has_agent_tool = turn
                .tools
                .iter()
                .any(|tool| matches!(tool["name"].as_str(), Some("Agent" | "Task" | "Workflow")));
            let previous_message = state
                .stored
                .messages
                .last()
                .and_then(|row| row.get("id"))
                .cloned();
            match save_assistant(
                host,
                id,
                state,
                turn,
                content.clone(),
                AssistantEnd::Completed(&cost, &usage),
                (&cumulative, &epoch),
            )
            .await
            {
                Ok(()) => {
                    if state.stored.messages.last().and_then(|row| row.get("id"))
                        != previous_message.as_ref()
                    {
                        if codex {
                            publish_codex_usage(app, id, state, turn, &event_usage).await;
                        }
                        publish_role_usage(app, id, turn, &event_usage, has_agent_tool).await;
                        if let Err(error) = history::consume_rotation(app, id, state).await {
                            eprintln!(
                                "[multicc-gateway] context checkpoint consumption failed ({id}): {error}"
                            );
                        }
                    }
                    let active_cli = store::cli(&state.stored.record);
                    let active_thread_id = state.stored.native_id.clone();
                    let now_done = auth_runtime::now_ms() as i64;
                    completed_context_usage = prompt_assembly::extract_last_context_usage(
                        &active_cli,
                        &active_thread_id,
                        now_done,
                        &turn.observed_roles,
                        &event_usage,
                        optional_text(&state.stored.record, "model").as_deref(),
                    );
                    completed_ledger_update = Some(prompt_assembly::finalize_turn_ledger(
                        &state.stored.record,
                        &active_cli,
                        &active_thread_id,
                        turn.pending_ledger.as_ref(),
                        completed_context_usage.as_ref(),
                    ));
                    let count = state
                        .stored
                        .messages
                        .iter()
                        .filter(|message| is_role(message, "assistant"))
                        .count();
                    let mut result = V::object(vec![
                        ("type", V::from("result")),
                        ("total_cost_usd", cost),
                        ("usage", usage),
                        (
                            "durationMs",
                            V::Number(turn.start.elapsed().as_millis() as f64),
                        ),
                        ("num_turns", V::Number(count as f64)),
                        ("modelAttribution", turn.route.model_attribution()),
                    ]);
                    if let Some(timeline) = turn.timeline_frame() {
                        quota_guard::set(&mut result, "timeline", timeline);
                    }
                    host.publish(id, turn.attempt_frame(result), false);
                    if store::is_claude(&state.stored.record) {
                        host.publish(id, turn.attempt_frame(value(event)), false);
                    }
                    "succeeded"
                }
                Err(error) => {
                    durable = false;
                    failure_detail = Some(format!("result not durable: {error}"));
                    host.publish(id, error_frame("chat_result_not_durable", &error), false);
                    "failed"
                }
            }
        }
        Outcome::Result(event) => {
            let detail = turn
                .error
                .take()
                .or_else(|| {
                    event["errors"].as_array().map(|errors| {
                        errors
                            .iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                })
                .filter(|error| !error.is_empty())
                .or_else(|| event["result"].as_str().map(ToOwned::to_owned))
                .unwrap_or_else(|| {
                    format!(
                        "{} returned a failed result",
                        store::display_name(&store::cli(&state.stored.record))
                    )
                });
            if let Err(save_error) = save_assistant(
                host,
                id,
                state,
                turn,
                content.clone(),
                AssistantEnd::Failed,
                (&V::Undefined, &V::Undefined),
            )
            .await
            {
                durable = false;
                host.publish(
                    id,
                    error_frame("chat_result_not_durable", &save_error),
                    false,
                );
            }
            if turn.task.is_some() {
                let safe = api_contract::sanitize(
                    &V::from(detail.as_str()),
                    &JsString::from("chat_provider_error"),
                );
                host.publish(
                    id,
                    turn.attempt_frame(V::object(vec![
                        ("type", V::from("result")),
                        (
                            "subtype",
                            event["subtype"].as_str().map_or(V::Undefined, V::from),
                        ),
                        ("is_error", V::Bool(true)),
                        ("replayFence", V::from(fence)),
                        ("errors", V::Array(vec![V::String(safe)])),
                    ])),
                    false,
                );
            }
            failure_detail = Some(detail.clone());
            api_error =
                frames::provider_failure(host, id, turn, &detail, event["subtype"].as_str(), fence);
            "failed"
        }
        Outcome::Failed(error) => {
            if let Err(save_error) = save_assistant(
                host,
                id,
                state,
                turn,
                content.clone(),
                AssistantEnd::Failed,
                (&V::Undefined, &V::Undefined),
            )
            .await
            {
                durable = false;
                host.publish(
                    id,
                    error_frame("chat_result_not_durable", &save_error),
                    false,
                );
            }
            failure_detail = Some(error.clone());
            api_error = frames::provider_failure(host, id, turn, &error, None, fence);
            "failed"
        }
        Outcome::WaitingForUser | Outcome::Cancelled => {
            let waiting = matches!(outcome, Outcome::WaitingForUser);
            let assistant_end = if waiting {
                AssistantEnd::WaitingForUser
            } else {
                AssistantEnd::Cancelled
            };
            if let Err(error) = save_assistant(
                host,
                id,
                state,
                turn,
                content.clone(),
                assistant_end,
                (&V::Undefined, &V::Undefined),
            )
            .await
            {
                durable = false;
                host.publish(id, error_frame("chat_result_not_durable", &error), false);
            }
            if waiting {
                "waiting"
            } else {
                "released"
            }
        }
    };

    let failure = (phase == "failed").then(|| {
        json!({
            "message": failure_detail,
            "apiError": js::to_serde(&api_error),
        })
    });
    OutcomeSettlement {
        phase,
        api_error,
        failure,
        durable,
        completed_context_usage,
        completed_ledger_update,
    }
}

fn owner_already_closed_turn(error: &str) -> bool {
    let trimmed = error.trim();
    if matches!(trimmed, "turn_not_active" | "writer_lease_stale") {
        return true;
    }
    serde_json::from_str::<Value>(trimmed)
        .ok()
        .and_then(|value| value.get("code").and_then(Value::as_str).map(str::to_owned))
        .is_some_and(|code| matches!(code.as_str(), "turn_not_active" | "writer_lease_stale"))
}

async fn transition_question_owner(
    app: &Arc<App>,
    id: &str,
    record: &V,
    turn_id: &str,
    turn: &Active,
    phase: &'static str,
) -> Result<Option<String>, String> {
    let root = app.data_root.clone();
    let session_id = id.to_owned();
    let record = record.clone();
    let command = value(json!({
        "action": "finishNative",
        "turnId": turn_id,
        "succeeded": matches!(phase, "succeeded" | "waiting"),
        "keepWriter": turn.delivery.is_some(),
    }));
    let scheduler = app.orchestration.clone();
    let question = shell::blocking(move || {
        let finished = question::transition(&scheduler, &session_id, &record, command)?;
        if finished.result["ok"] != true {
            return Err(finished.result.to_string());
        }
        question::read(&root, &session_id, &record)
    })
    .await?;
    Ok(multicc_core::session_question::is_open(&question.pending)
        .then(|| optional_text(&question.pending, "requestId"))
        .flatten())
}

#[allow(clippy::too_many_arguments)]
async fn persist_task_state_and_board(
    app: &Arc<App>,
    host: &Host,
    id: &str,
    state: &mut Session,
    turn: &Active,
    turn_id: &str,
    phase: &'static str,
    awaiting: Option<&str>,
    api_error: &V,
    had_api_error: bool,
    completed_context_usage: Option<&multicc_core::auto_context_rollover::LastContextUsage>,
    completed_ledger_update: Option<&(
        Option<multicc_core::prompt_ledger::ThreadPromptLedger>,
        bool,
    )>,
) -> (&'static str, bool) {
    let session_id = id.to_owned();
    let turn_id_owned = turn_id.to_owned();
    let task_opt = turn.task.clone();
    let cancel_reason = cancel_reason_for_source(turn.cancel_source);
    let persisted_error = api_error.clone();
    let auto_route = if phase == "succeeded" {
        provider::remembered_route(
            &app.data_root,
            &app.home_dir,
            &state.stored.record,
            &turn.route,
        )
    } else if phase == "failed" {
        provider::remembered_route_on_failure(
            &app.data_root,
            &app.home_dir,
            &state.stored.record,
            &turn.route,
            api_error,
        )
    } else {
        None
    };
    let now_end = auth_runtime::now_ms();
    let (classify_state, run_state) =
        classify_and_run_state(phase, awaiting.is_some(), turn.cancel_source);
    let prev_task_state = state
        .stored
        .record
        .get("taskState")
        .map(js::to_serde)
        .unwrap_or(Value::Null);
    let dir_id = optional_text(&state.stored.record, "dirId");
    let _records = host.records.lock().await;
    let updated = async {
        let owner = app.session_records()?;
        let task_for_record = task_opt.clone();
        let persisted_context_usage = completed_context_usage.cloned();
        let persisted_ledger_update = completed_ledger_update.cloned();
        shell::blocking(move || {
            store::update_record(&owner, &session_id, |record| {
                let mut state = record
                    .get("taskState")
                    .filter(|state| matches!(state, V::Object(_)))
                    .cloned()
                    .unwrap_or_else(|| V::Object(Vec::new()));
                let prev_classify = store::text(&state, "classifyState");
                if let Some(task) = task_for_record {
                    quota_guard::set(&mut state, "taskId", V::from(task));
                }
                quota_guard::set(&mut state, "userInputSignalTurnId", V::from(turn_id_owned));
                quota_guard::set(&mut state, "apiError", persisted_error);
                quota_guard::set(&mut state, "classifyState", V::from(classify_state));
                if prev_classify != classify_state {
                    quota_guard::set(&mut state, "classifyUpdatedAt", V::Number(now_end));
                }
                quota_guard::set(&mut state, "goalState", V::Null);
                quota_guard::set(&mut state, "phase", V::from("idle"));
                quota_guard::set(&mut state, "runState", V::from(run_state));
                quota_guard::set(&mut state, "endedAt", V::Number(now_end));
                quota_guard::set(&mut state, "lastTurnEndedAt", V::Number(now_end));
                if phase == "released" {
                    quota_guard::set(&mut state, "cancelledAt", V::Number(now_end));
                    quota_guard::set(&mut state, "cancelReason", V::from(cancel_reason));
                } else {
                    quota_guard::set(&mut state, "cancelledAt", V::Null);
                    quota_guard::set(&mut state, "cancelReason", V::Null);
                }
                quota_guard::set(record, "taskState", state);
                if let Some(auto_route) = auto_route {
                    quota_guard::set(record, "autoProviderLastRoute", auto_route);
                }
                if let Some(context_usage) = persisted_context_usage {
                    quota_guard::set(
                        record,
                        "lastContextUsage",
                        js::from_serde(&json!(context_usage)),
                    );
                }
                if let Some((next_ledger, _compacted)) = persisted_ledger_update {
                    quota_guard::set(
                        record,
                        "nativePromptLedger",
                        next_ledger.map_or(V::Null, |ledger| js::from_serde(&json!(ledger))),
                    );
                }
            })
        })
        .await
    }
    .await;
    drop(_records);
    let mut persisted_ok = true;
    match updated {
        Ok(record) => {
            let next_task_state = record
                .get("taskState")
                .map(js::to_serde)
                .unwrap_or(Value::Null);
            lifecycle::refresh_live(state, record, None).await;
            if had_api_error || frames::task_state(&state.stored).is_some() {
                host.publish(
                    id,
                    turn.attribute(frames::task_state_payload(&state.stored)),
                    false,
                );
            }
            let emitted = crate::app::standalone_events::emit_task_state_changes(
                app,
                id,
                dir_id.as_deref(),
                Some(&prev_task_state),
                Some(&next_task_state),
            )
            .await;
            if emitted.iter().any(|kind| kind == "task.achieved") {
                crate::app::memory_auto::enqueue_employee_distill(Arc::clone(app), id.to_owned());
                if let Some(tid) = next_task_state["taskId"].as_str().filter(|s| !s.is_empty()) {
                    let app_for_task = Arc::clone(app);
                    let sid = id.to_owned();
                    let tid = tid.to_owned();
                    let title = next_task_state["goal"]
                        .as_str()
                        .unwrap_or("")
                        .trim()
                        .to_owned();
                    tokio::spawn(async move {
                        let _ = crate::app::memory_auto::enqueue_task_memory_distill(
                            &app_for_task,
                            &sid,
                            &tid,
                            &title,
                        )
                        .await;
                    });
                }
            }
        }
        Err(error) => {
            persisted_ok = false;
            host.publish(
                id,
                error_frame("chat_task_state_not_durable", &error),
                false,
            );
        }
    }
    if let Some(task) = task_opt {
        let root = app.data_root.clone();
        if let Err(error) = shell::blocking(move || {
            let _ = first_tasks::sync_task_board_run_state(&root, &task, run_state, now_end)?;
            Ok(())
        })
        .await
        {
            eprintln!("[multicc-gateway] unable to sync task_board finish state ({id}): {error}");
        }
    }
    let _ = crate::app::air_routes::native::refresh_after_write(app).await;
    (classify_state, persisted_ok)
}

#[allow(clippy::too_many_arguments)]
async fn emit_route_and_notify(
    app: &Arc<App>,
    host: &Host,
    id: &str,
    state: &Session,
    turn: &Active,
    codex: bool,
    is_system_session: bool,
    phase: &'static str,
    awaiting: Option<&str>,
    fence: &'static str,
    api_error: &V,
) -> NotifySummary {
    let route_phase = if phase == "waiting" {
        "released"
    } else {
        phase
    };
    let mut route_event = turn.route.event(id, route_phase, fence);
    quota_guard::set(
        &mut route_event,
        "errorCategory",
        api_error.get("category").cloned().unwrap_or(V::Null),
    );
    let reason = if phase == "waiting" {
        "user_input_required"
    } else {
        "finalize"
    };
    quota_guard::set(&mut route_event, "reasonCode", V::from(reason));
    host.publish(id, turn.attribute(route_event), false);

    let (effective_phase, effective_classify) = resolve_effective_phase(phase, awaiting.is_some());
    let goal = state
        .stored
        .record
        .get("taskState")
        .and_then(|task| optional_text(task, "goal"))
        .unwrap_or_default();
    let dir_id = optional_text(&state.stored.record, "dirId");
    let mut short_code = frames::task_short_code(&state.stored);
    if short_code.is_empty() {
        let task_for_code = turn.task.clone().or_else(|| {
            state
                .stored
                .record
                .get("taskState")
                .and_then(|task| optional_text(task, "taskId"))
        });
        if task_for_code.is_some() {
            let root = app.data_root.clone();
            short_code = shell::blocking(move || {
                lifecycle::task_short_code(&root, task_for_code.as_deref())
            })
            .await
            .unwrap_or_default();
        }
    }
    let unexpected_cancel =
        effective_phase == "released" && !is_user_manual_cancel(turn.cancel_source);
    let notify_phase = if unexpected_cancel {
        "failed"
    } else {
        effective_phase
    };
    let error_notice = if effective_phase == "failed" {
        Some(
            optional_text(api_error, "userAction")
                .or_else(|| optional_text(api_error, "rootCause"))
                .or_else(|| optional_text(api_error, "reason"))
                .unwrap_or_else(|| "API 异常，未自动重试".to_owned()),
        )
    } else if unexpected_cancel {
        Some(match turn.cancel_source {
            Some("shutdown") => "服务重启导致中断".to_owned(),
            _ => "执行被异常中断".to_owned(),
        })
    } else {
        None
    };
    let should_emit_notify =
        (!is_system_session || turn.task.is_some()) || (codex && phase != "failed");
    if should_emit_notify {
        let (notify_js, notify_json) = frames::notify_frame(
            notify_phase,
            &goal,
            Some(effective_classify),
            None,
            &short_code,
            error_notice.as_deref(),
        );
        host.publish(id, turn.attribute(notify_js), false);
        crate::app::workspace_stream::mirror_notify(app, dir_id.as_deref(), id, &notify_json).await;
    }

    NotifySummary {
        effective_phase,
        effective_classify,
        goal,
        error_notice,
    }
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_post_turn_effects(
    app: &Arc<App>,
    host: &Host,
    id: &str,
    state: &Session,
    turn: &Active,
    turn_id: &str,
    phase: &'static str,
    awaiting: Option<&str>,
    content: &str,
    api_error: &V,
    durable: bool,
    is_system_session: bool,
    prior_goal_empty: bool,
    final_classify_state: Option<&'static str>,
    notify: &NotifySummary,
) -> Option<Value> {
    let mut record = js::to_serde(&state.stored.record);
    record["id"] = json!(id);
    let unattended_active = record["unattended"]["status"] == "active";
    let has_assistant_text = !js::js_trim(content).is_empty()
        || state.stored.messages.iter().any(|row| {
            is_role(row, "assistant") && !js::js_trim(&store::text(row, "content")).is_empty()
        });
    let held = is_push_held_by_unattended(
        notify.effective_phase,
        unattended_active,
        awaiting.is_some(),
        has_assistant_text,
    );
    let d_newly_completed = if durable && phase == "succeeded" {
        let lineage_kind = state
            .stored
            .messages
            .iter()
            .rev()
            .find(|row| is_role(row, "user") && store::text(row, "turnId") == turn_id)
            .and_then(|row| optional_text(row, "taskSource"))
            .filter(|source| source == "trigger");
        crate::app::standalone_events::completed(app, &record, turn_id, lineage_kind.as_deref())
            .await
    } else {
        false
    };
    if d_newly_completed && !is_system_session {
        let app_for_review = Arc::clone(app);
        let sid_for_review = id.to_owned();
        tokio::spawn(async move {
            let _ = crate::app::memory_auto::maybe_enqueue_memory_review(
                &app_for_review,
                &sid_for_review,
            )
            .await;
        });
    }
    let session_kind = store::text(&state.stored.record, "kind");
    let will_spawn_classify = should_spawn_turn_classify(
        durable,
        is_system_session,
        &session_kind,
        final_classify_state,
        prior_goal_empty,
    );
    let label = record["label"].as_str().unwrap_or("");
    let should_push_d = durable && notify.effective_classify == "D" && d_newly_completed && !held;
    let defer_d_push = should_push_d
        && will_spawn_classify
        && app.aux_jobs.get().is_some()
        && crate::app::aux_transport::status_summary(&app.data_root)["configured"] == true;
    if will_spawn_classify {
        let msgs: Vec<Value> = state
            .stored
            .messages
            .iter()
            .rev()
            .take(8)
            .map(js::to_serde)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let anchor_message_id = multicc_core::turn_classify::latest_anchor_message_id(&msgs);
        crate::app::turn_classify::spawn_turn_classify(
            app.clone(),
            crate::app::turn_classify::TurnClassifyTrigger {
                session_id: id.to_owned(),
                turn_id: Some(turn_id.to_owned()),
                task_id: turn.task.clone(),
                anchor_message_id,
                latest_reply: (!content.trim().is_empty()).then(|| content.to_owned()),
                source: "turn-end",
                push_deferral: defer_d_push.then(|| crate::app::turn_classify::TurnPushDeferral {
                    label: label.to_owned(),
                    fallback_goal: notify.goal.clone(),
                }),
            },
        );
    }
    if durable && !is_system_session {
        crate::app::message_search_worker::notify_session_updated(app, id);
    }
    if should_push_d && !defer_d_push {
        crate::app::web_push::turn_notification_with(
            app,
            &crate::app::web_push::TurnNotificationSpec {
                session_id: id,
                label,
                classify_state: "D",
                goal_state: None,
                body: (!notify.goal.trim().is_empty()).then_some(notify.goal.as_str()),
                turn_id: Some(turn_id),
                error_category: None,
                bypass_cooldown: false,
            },
        );
    } else if durable
        && notify.effective_classify == "W"
        && (!is_system_session || turn.task.is_some())
        && !held
        && (phase != "succeeded" || d_newly_completed)
    {
        crate::app::web_push::turn_notification_with(
            app,
            &crate::app::web_push::TurnNotificationSpec {
                session_id: id,
                label,
                classify_state: "W",
                goal_state: None,
                body: (!notify.goal.trim().is_empty()).then_some(notify.goal.as_str()),
                turn_id: Some(turn_id),
                error_category: None,
                bypass_cooldown: false,
            },
        );
    } else if durable && phase == "failed" && (!is_system_session || turn.task.is_some()) && !held {
        let err_cat = optional_text(api_error, "category");
        crate::app::web_push::turn_notification_with(
            app,
            &crate::app::web_push::TurnNotificationSpec {
                session_id: id,
                label,
                classify_state: "E",
                goal_state: None,
                body: notify.error_notice.as_deref(),
                turn_id: Some(turn_id),
                error_category: err_cat.as_deref(),
                bypass_cooldown: false,
            },
        );
    }
    host.hub.clear_replay(id);
    host.publish(
        id,
        turn.attribute(value(json!({"type":"stream_end","turnId":turn_id}))),
        false,
    );
    let anchor_message_id = state
        .stored
        .messages
        .iter()
        .rev()
        .find(|row| store::text(row, "turnId") == turn_id)
        .and_then(|row| optional_text(row, "id"));
    build_unattended_facts(UnattendedFactsInput {
        durable,
        phase,
        awaiting,
        turn_id,
        task_id: turn.task.as_deref(),
        cancel_source: turn.cancel_source,
        api_error,
        anchor_message_id,
    })
}

async fn publish_codex_usage(
    app: &App,
    id: &str,
    state: &mut Session,
    turn: &Active,
    event_usage: &Value,
) {
    let provider = store::text(&turn.route.scope, "providerId");
    let host = &app.native_chat;
    let _serial = host.usage_lock.lock().await;
    let root = app.data_root.clone();
    let session = id.to_owned();
    let usage = event_usage.clone();
    let saved = shell::blocking(move || {
        let totals = usage::record(&root, &session, &provider, &usage)?;
        let windows = usage::windows(&root, &session, &provider);
        Ok((totals, windows))
    })
    .await;
    match saved {
        Ok((totals, windows)) => {
            if let Some(totals) = totals {
                state.stored.token_usage = value(totals);
            }
            match windows {
                Ok(windows) => host.publish(
                    id,
                    turn.attempt_frame(value(
                        json!({"type":"provider_token_stats","windows":windows}),
                    )),
                    false,
                ),
                Err(error) => {
                    eprintln!("[multicc-gateway] native Codex usage windows failed: {error}")
                }
            }
        }
        Err(error) => eprintln!("[multicc-gateway] native Codex usage write failed: {error}"),
    }
}

async fn publish_role_usage(
    app: &App,
    id: &str,
    turn: &Active,
    usage: &Value,
    has_agent_tool: bool,
) {
    let provider = store::text(&turn.route.scope, "providerId");
    let name = js::js_to_string(&turn.route.provider_name).to_string_lossy();
    let model = if turn.route.model.is_nullish() {
        json!("_default_")
    } else {
        js::to_serde(&turn.route.model)
    };
    let Some(role) = turn
        .observed_roles
        .snapshot(&provider, &name, &model, usage, has_agent_tool)
    else {
        return;
    };
    let host = &app.native_chat;
    let root = app.data_root.clone();
    let snapshot = role.clone();
    let written = shell::blocking(move || {
        let day = chrono::Local::now().date_naive().to_string();
        multicc_core::usage::record_role_turn(&root, &day, &snapshot)
    })
    .await;
    if let Err(error) = written {
        eprintln!("[multicc-gateway] native role usage write failed: {error}");
        return;
    }
    host.role_snapshots
        .lock()
        .await
        .insert(id.to_owned(), role.clone());
    host.publish(
        id,
        turn.attribute(value(json!({"type":"role_token_stats","role":role}))),
        false,
    );
}

enum AssistantEnd<'a> {
    Completed(&'a V, &'a V),
    WaitingForUser,
    Cancelled,
    Failed,
}

async fn save_assistant(
    host: &Host,
    id: &str,
    state: &mut Session,
    turn: &mut Active,
    content: String,
    end: AssistantEnd<'_>,
    (cumulative, epoch): (&V, &V),
) -> Result<(), String> {
    // Idempotency guard: if a previous finalization attempt persisted this
    // turn's assistant row before failing transiently in Stage 2, a later
    // reconciler retry must not append a duplicate assistant bubble.
    if state
        .stored
        .messages
        .iter()
        .rev()
        .take(8)
        .any(|row| is_role(row, "assistant") && store::text(row, "turnId") == turn.id)
    {
        return Ok(());
    }
    if content.is_empty()
        && turn.tools.is_empty()
        && (!matches!(end, AssistantEnd::Completed(..)) || turn.delivery.is_none())
    {
        return Ok(());
    }
    let mut row = value(json!({"role":"assistant","content":content}));
    let now_ms = auth_runtime::now_ms();
    let failed_turn = matches!(end, AssistantEnd::Cancelled | AssistantEnd::Failed);
    let settled_progress = turn
        .live_trace
        .settled_snapshot(now_ms, failed_turn)
        .or_else(|| {
            (!turn.tools.is_empty())
                .then(|| {
                    multicc_core::turn_progress::live_trace::turn_progress_from_history_tools(
                        &turn.tools,
                        &content,
                        &turn.id,
                    )
                })
                .flatten()
        });
    if let Some(progress) = settled_progress {
        quota_guard::set(&mut row, "turnProgress", value(progress));
    }
    if !turn.tools.is_empty() {
        quota_guard::set(
            &mut row,
            "tools",
            value(json!(std::mem::take(&mut turn.tools))),
        );
    }
    if let AssistantEnd::Completed(cost, usage) = end {
        if let Some(checkpoint) =
            history::pending_checkpoint(&state.stored.record).and_then(|handoff| handoff.get("id"))
        {
            quota_guard::set(&mut row, "contextCheckpointId", checkpoint.clone());
        }
        quota_guard::set(
            &mut row,
            "cost",
            if cost.is_nullish() {
                V::Null
            } else {
                cost.clone()
            },
        );
        quota_guard::set(&mut row, "usage", usage.clone());
        if !cumulative.is_nullish() {
            quota_guard::set(&mut row, "usageCumulative", cumulative.clone());
            quota_guard::set(&mut row, "usageEpoch", epoch.clone());
        }
        quota_guard::set(&mut row, "modelAttribution", turn.route.model_attribution());
        if turn.timeline.is_some() {
            quota_guard::set(
                &mut row,
                "durationMs",
                V::Number(turn.start.elapsed().as_millis() as f64),
            );
            if let Some(timeline) = turn.timeline_frame() {
                quota_guard::set(&mut row, "timeline", timeline);
            }
        }
    } else {
        quota_guard::set(&mut row, "partial", V::Bool(true));
        if matches!(end, AssistantEnd::Cancelled) {
            quota_guard::set(&mut row, "cancelled", V::Bool(true));
        }
        if matches!(end, AssistantEnd::Failed) {
            quota_guard::set(&mut row, "error", V::Bool(true));
            quota_guard::set(&mut row, "modelAttribution", turn.route.model_attribution());
            if turn.timeline.is_some() {
                quota_guard::set(
                    &mut row,
                    "durationMs",
                    V::Number(turn.start.elapsed().as_millis() as f64),
                );
                if let Some(timeline) = turn.timeline_frame() {
                    quota_guard::set(&mut row, "timeline", timeline);
                }
            }
        }
    }
    quota_guard::set(&mut row, "ts", V::Number(auth_runtime::now_ms()));
    quota_guard::set(&mut row, "turnId", V::from(turn.id.as_str()));
    for (field, value) in [("taskId", &turn.task), ("deliveryId", &turn.delivery)] {
        if let Some(value) = value {
            quota_guard::set(&mut row, field, V::from(value.as_str()));
        }
    }
    quota_guard::set(
        &mut row,
        "id",
        V::from(new_id("m").map_err(|(_, error)| error)?),
    );
    save_row(&mut state.stored, row.clone()).await?;
    host.publish(id, metadata(&row), false);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_fence_prefers_tool_intent_over_visible_output() {
        assert_eq!(classify_replay_fence(true, true), "tool_intent");
        assert_eq!(classify_replay_fence(true, false), "tool_intent");
        assert_eq!(classify_replay_fence(false, true), "visible_output");
        assert_eq!(classify_replay_fence(false, false), "none");
    }

    #[test]
    fn classify_and_run_state_maps_all_phases_and_open_question_override() {
        assert_eq!(
            classify_and_run_state("succeeded", false, None),
            ("D", "succeeded")
        );
        assert_eq!(
            classify_and_run_state("succeeded", true, None),
            ("W", "waiting")
        );
        assert_eq!(
            classify_and_run_state("waiting", false, None),
            ("W", "waiting")
        );
        assert_eq!(
            classify_and_run_state("failed", false, None),
            ("E", "error")
        );
        assert_eq!(
            classify_and_run_state("failed", true, None),
            ("W", "waiting")
        );
        // Only explicit manual cancellation settles to idle; shutdown / upstream cancel are errors.
        assert_eq!(
            classify_and_run_state("released", false, Some("manual_cancel")),
            ("E", "idle")
        );
        assert_eq!(
            classify_and_run_state("released", false, Some("shutdown")),
            ("E", "error")
        );
        assert_eq!(
            classify_and_run_state("released", false, None),
            ("E", "error")
        );
    }

    #[test]
    fn cancel_reason_distinguishes_manual_shutdown_and_provider_cancel() {
        assert_eq!(
            cancel_reason_for_source(Some("manual_cancel")),
            "user_cancelled"
        );
        assert_eq!(cancel_reason_for_source(Some("shutdown")), "server_restart");
        assert_eq!(cancel_reason_for_source(None), "provider_cancelled");
        assert_eq!(cancel_reason_for_source(Some("watchdog")), "interrupted");
    }

    #[test]
    fn resolve_effective_phase_only_promotes_succeeded_when_question_open() {
        assert_eq!(
            resolve_effective_phase("succeeded", false),
            ("succeeded", "D")
        );
        assert_eq!(resolve_effective_phase("succeeded", true), ("waiting", "W"));
        assert_eq!(resolve_effective_phase("waiting", false), ("waiting", "W"));
        assert_eq!(resolve_effective_phase("failed", true), ("failed", "E"));
        assert_eq!(resolve_effective_phase("released", true), ("released", "E"));
    }

    #[test]
    fn unattended_push_hold_matrix_matches_contract() {
        // Inactive unattended never holds push.
        assert!(!is_push_held_by_unattended("failed", false, false, false));
        assert!(!is_push_held_by_unattended("waiting", false, true, true));
        assert!(!is_push_held_by_unattended("succeeded", false, false, true));

        // Active unattended always holds failed turns.
        assert!(is_push_held_by_unattended("failed", true, false, false));

        // Waiting holds if either question is open or assistant produced text.
        assert!(!is_push_held_by_unattended("waiting", true, false, false));
        assert!(is_push_held_by_unattended("waiting", true, true, false));
        assert!(is_push_held_by_unattended("waiting", true, false, true));

        // Succeeded holds only when assistant produced text.
        assert!(!is_push_held_by_unattended("succeeded", true, false, false));
        assert!(is_push_held_by_unattended("succeeded", true, false, true));
    }

    #[test]
    fn turn_classify_spawns_only_for_durable_chat_d_or_goal_less_w() {
        assert!(should_spawn_turn_classify(
            true,
            false,
            "chat",
            Some("D"),
            false
        ));
        assert!(should_spawn_turn_classify(
            true,
            false,
            "chat",
            Some("W"),
            true
        ));
        assert!(!should_spawn_turn_classify(
            true,
            false,
            "chat",
            Some("W"),
            false
        ));
        assert!(!should_spawn_turn_classify(
            true,
            false,
            "chat",
            Some("E"),
            true
        ));
        assert!(!should_spawn_turn_classify(
            false,
            false,
            "chat",
            Some("D"),
            true
        ));
        assert!(!should_spawn_turn_classify(
            true,
            true,
            "chat",
            Some("D"),
            true
        ));
        assert!(!should_spawn_turn_classify(
            true,
            false,
            "terminal",
            Some("D"),
            true
        ));
    }

    #[test]
    fn build_unattended_facts_emits_settle_cancel_and_fault_shapes() {
        assert_eq!(
            build_unattended_facts(UnattendedFactsInput {
                durable: false,
                phase: "succeeded",
                awaiting: None,
                turn_id: "t1",
                task_id: None,
                cancel_source: None,
                api_error: &V::Null,
                anchor_message_id: None,
            }),
            None
        );

        let settle_d = build_unattended_facts(UnattendedFactsInput {
            durable: true,
            phase: "succeeded",
            awaiting: None,
            turn_id: "t1",
            task_id: Some("tsk_1"),
            cancel_source: None,
            api_error: &V::Null,
            anchor_message_id: Some("m_1".into()),
        })
        .unwrap();
        assert_eq!(
            settle_d,
            json!({
                "kind": "settle",
                "settle": "D",
                "turnId": "t1",
                "taskId": "tsk_1",
                "anchorMessageId": "m_1",
            })
        );

        let settle_w = build_unattended_facts(UnattendedFactsInput {
            durable: true,
            phase: "waiting",
            awaiting: Some("req_1"),
            turn_id: "t2",
            task_id: None,
            cancel_source: None,
            api_error: &V::Null,
            anchor_message_id: None,
        })
        .unwrap();
        assert_eq!(settle_w["kind"], "settle");
        assert_eq!(settle_w["settle"], "W");

        let cancel = build_unattended_facts(UnattendedFactsInput {
            durable: true,
            phase: "released",
            awaiting: None,
            turn_id: "t3",
            task_id: None,
            cancel_source: Some("manual_cancel"),
            api_error: &V::Null,
            anchor_message_id: None,
        })
        .unwrap();
        assert_eq!(cancel["kind"], "cancel");
        assert_eq!(cancel["cancelSource"], "manual_cancel");

        let api_err = value(json!({"category": "rate_limit", "retryAt": 123456}));
        let fault = build_unattended_facts(UnattendedFactsInput {
            durable: true,
            phase: "failed",
            awaiting: None,
            turn_id: "t4",
            task_id: None,
            cancel_source: None,
            api_error: &api_err,
            anchor_message_id: Some("m_4".into()),
        })
        .unwrap();
        assert_eq!(fault["kind"], "fault");
        assert_eq!(fault["faultCategory"], "rate_limit");
        assert_eq!(fault["retryNotBefore"], 123456);
        assert_eq!(fault["retryScheduled"], false);
        assert_eq!(fault["handoffPending"], false);
    }

    #[test]
    fn append_text_respects_limit_on_utf8_char_boundary() {
        let mut buf = "hi".to_string();
        // '中' is 3 bytes (total would be 5); with limit=4 it must not split mid-char.
        append_text_with_limit(&mut buf, "中文", 4);
        assert_eq!(buf, "hi");

        let mut buf2 = "hi".to_string();
        append_text_with_limit(&mut buf2, "中文", 5);
        assert_eq!(buf2, "hi中");
    }

    #[test]
    fn insert_queued_cancel_source_settles_as_deliberate_user_cancel() {
        for src in [
            "manual_cancel",
            "insert_queued",
            "force_insert",
            "new_user_message",
        ] {
            assert!(is_user_manual_cancel(Some(src)), "{src}");
            assert_eq!(
                cancel_reason_for_source(Some(src)),
                "user_cancelled",
                "{src}"
            );
            assert_eq!(
                classify_and_run_state("released", false, Some(src)),
                ("E", "idle")
            );
        }
        assert!(!is_user_manual_cancel(Some("shutdown")));
        assert!(!is_user_manual_cancel(None));
    }

    #[test]
    fn owner_already_closed_turn_recognizes_terminal_owner_codes_only() {
        assert!(owner_already_closed_turn(
            r#"{"ok":false,"code":"turn_not_active"}"#
        ));
        assert!(owner_already_closed_turn(
            r#"{"ok":false,"code":"writer_lease_stale"}"#
        ));
        assert!(owner_already_closed_turn("turn_not_active"));
        assert!(owner_already_closed_turn("writer_lease_stale"));
        assert!(!owner_already_closed_turn(
            r#"{"ok":false,"code":"writer_stop_unverified"}"#
        ));
        assert!(!owner_already_closed_turn("database is locked"));
        assert!(!owner_already_closed_turn(""));
    }
}

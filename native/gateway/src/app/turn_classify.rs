//! Rust-native asynchronous turn-end goal/phase/goalState classifier.
//!
//! Deterministic turn-end state letters (`P`/`D`/`W`/`B`/`E`) are owned by
//! `ws_chat_native`. This module submits best-effort `intent_classify` jobs to
//! `app.aux_jobs` to determine `{goal, phase, goalState}` (splitting `D` into
//! `achieved` / `interact` / `null`), guards against stale/superseded turns and
//! manual overrides, persists to both `session_records` and `orchestration.sqlite`,
//! broadcasts `task_state` WS frames, invalidates Air, and emits derived `task.*`
//! events (`task.achieved`, `task.needs_interaction`, `task.goal_resolved`).
use std::sync::Arc;

use multicc_core::{
    js::{self, JsValue as V},
    random_id::random_uuid_v4,
    turn_classify::{
        build_conversation_prompt, build_system_prompt, latest_anchor_message_id, parse_output,
        TurnClassifyVerdict,
    },
};
use serde_json::{json, Value};

use super::{now_ms, App};
use crate::ws_chat_native::{frames, lifecycle};

const CLASSIFY_MAX_TOKENS: u64 = 512;

#[derive(Debug, Clone)]
pub(crate) struct InflightEntry {
    pub job_id: String,
}

#[derive(Debug, Clone)]
pub(crate) struct TurnClassifyTrigger {
    pub session_id: String,
    pub turn_id: Option<String>,
    pub task_id: Option<String>,
    pub anchor_message_id: Option<String>,
    pub latest_reply: Option<String>,
    pub source: &'static str,
}

#[derive(Debug)]
pub(crate) struct CommitOutcome {
    pub prev_task_state: Value,
    pub next_task_state: Value,
    pub updated_record: V,
    pub dir_id: Option<String>,
}

/// Cancel any in-flight `intent_classify` Aux job tracked for `session_id`.
pub(crate) async fn cancel_for_session(app: &App, session_id: &str) {
    let prev = {
        let mut inflight = app.inflight_classify.lock().await;
        inflight.remove(session_id)
    };
    if let (Some(entry), Some(aux)) = (prev, app.aux_jobs.get()) {
        let _ = aux.cancel(&entry.job_id).await;
    }
}

/// Spawn a non-blocking turn-end or manual classification task for `trigger`.
pub(crate) fn spawn_turn_classify(app: Arc<App>, trigger: TurnClassifyTrigger) {
    tokio::spawn(async move {
        run_turn_classify(app, trigger).await;
    });
}

fn is_system_session(record: &Value) -> bool {
    matches!(record["type"].as_str(), Some("aux" | "gateway"))
        || record["kind"].as_str().is_some_and(|k| k != "chat")
}

/// Run one turn classification against `app.aux_jobs` and commit the verdict
/// if the session has not moved on in the meantime.
pub(crate) async fn run_turn_classify(app: Arc<App>, trigger: TurnClassifyTrigger) {
    let Some(aux) = app.aux_jobs.get().cloned() else {
        return;
    };
    let session_id = trigger.session_id.clone();
    let Ok(record) = lifecycle::read_record(&app, &session_id).await else {
        return;
    };
    if record.is_null() || is_system_session(&record) {
        return;
    }
    let live = lifecycle::live(&app, &session_id).await;
    if live["streaming"] == true {
        return;
    }
    let task_state = record.get("taskState").cloned().unwrap_or(Value::Null);
    if task_state["classifyState"] == "E"
        && task_state
            .get("cancelledAt")
            .and_then(Value::as_f64)
            .is_some_and(|n| n > 0.0)
    {
        return;
    }
    let history_rows = match lifecycle::read_history(&app, &session_id).await {
        Ok(rows) => rows.iter().map(js::to_serde).collect::<Vec<Value>>(),
        Err(_) => Vec::new(),
    };
    let Some(conversation_prompt) =
        build_conversation_prompt(&history_rows, trigger.latest_reply.as_deref())
    else {
        return;
    };
    let prior_goal = task_state["goal"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let system_prompt = build_system_prompt(prior_goal.as_deref());
    let anchor_id = trigger
        .anchor_message_id
        .clone()
        .or_else(|| latest_anchor_message_id(&history_rows));
    let task_id = trigger.task_id.clone().or_else(|| {
        task_state["taskId"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    });
    let Ok(job_id) = random_uuid_v4() else {
        return;
    };
    let triggered_at = now_ms() as f64;

    // Supersede any earlier in-flight classify for this session.
    let previous = {
        let mut inflight = app.inflight_classify.lock().await;
        inflight.insert(
            session_id.clone(),
            InflightEntry {
                job_id: job_id.clone(),
            },
        )
    };
    if let Some(prev) = previous {
        let _ = aux.cancel(&prev.job_id).await;
    }

    let job = json!({
        "id": job_id,
        "type": "intent_classify",
        "systemPrompt": system_prompt,
        "prompt": conversation_prompt,
        "meta": {
            "sessionName": session_id,
            "sessionId": session_id,
            "runId": job_id,
            "source": trigger.source,
            "turnId": trigger.turn_id,
            "taskId": task_id,
            "anchorMessageId": anchor_id,
            "maxTokens": CLASSIFY_MAX_TOKENS,
        },
    });

    let answer = aux.submit(&job, false).await;

    // Check whether this job is still the latest classify for the session before committing.
    let still_current = {
        let inflight = app.inflight_classify.lock().await;
        inflight
            .get(&session_id)
            .is_some_and(|entry| entry.job_id == job_id)
    };
    if !still_current {
        return;
    }

    let outcome = match answer {
        Ok(ans) if ans["ok"] == true => {
            let raw = ans["result"].as_str().unwrap_or("");
            commit_verdict(
                &app,
                &session_id,
                &job_id,
                triggered_at,
                trigger.turn_id.as_deref(),
                anchor_id.as_deref(),
                prior_goal.as_deref(),
                raw,
            )
            .await
        }
        _ => None,
    };

    // Release tracking entry if still ours.
    {
        let mut inflight = app.inflight_classify.lock().await;
        if inflight
            .get(&session_id)
            .is_some_and(|entry| entry.job_id == job_id)
        {
            inflight.remove(&session_id);
        }
    }

    if let Some(committed) = outcome {
        let _ = super::air_routes::native::refresh_after_write(&app).await;
        super::standalone_events::emit_task_state_changes(
            &app,
            &session_id,
            committed.dir_id.as_deref(),
            Some(&committed.prev_task_state),
            Some(&committed.next_task_state),
        )
        .await;
        app.native_chat.publish(
            &session_id,
            frames::task_state_payload_from_record(&committed.updated_record),
            false,
        );
    }
}

#[allow(clippy::too_many_arguments)]
async fn commit_verdict(
    app: &Arc<App>,
    session_id: &str,
    job_id: &str,
    triggered_at: f64,
    expected_turn_id: Option<&str>,
    expected_anchor_id: Option<&str>,
    prior_goal: Option<&str>,
    raw_output: &str,
) -> Option<CommitOutcome> {
    let current = lifecycle::task_state(app, session_id).await.ok()?;
    let classify_state = current["classifyState"].as_str().unwrap_or("D");
    let verdict: TurnClassifyVerdict = parse_output(raw_output, classify_state, prior_goal)?;

    // Re-check still-current right before acquiring session lock.
    {
        let inflight = app.inflight_classify.lock().await;
        if !inflight
            .get(session_id)
            .is_some_and(|entry| entry.job_id == job_id)
        {
            return None;
        }
    }

    match lifecycle::apply_turn_classify_verdict(
        app,
        session_id,
        job_id,
        triggered_at,
        expected_turn_id,
        expected_anchor_id,
        verdict,
    )
    .await
    {
        Ok(outcome) => outcome,
        Err(error) => {
            eprintln!("[multicc-gateway] turn_classify commit skipped ({session_id}): {error}");
            None
        }
    }
}

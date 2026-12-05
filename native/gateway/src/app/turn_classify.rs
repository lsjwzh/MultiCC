//! Rust-native asynchronous turn-end goal/phase/goalState classifier,
//! task title rewrite + board/SQLite/session sync, and periodic `scanAndReclassify`.
//!
//! Deterministic turn-end state letters (`P`/`D`/`W`/`B`/`E`) are owned by
//! `ws_chat_native`. This module submits best-effort `intent_classify` jobs to
//! `app.aux_jobs` to determine `{goal, phase, goalState}` (splitting `D` into
//! `achieved` / `interact` / `null`), guards against stale/superseded turns and
//! manual overrides, persists to `session_records` and `orchestration.sqlite`,
//! rewrites eligible task titles in `task_board.json` + `task-shells.sqlite` +
//! bound `session.label`, syncs `session.summary` / `workspace_stream`,
//! triggers best-effort `task_board_classify`, invalidates Air, broadcasts
//! `task_state` WS frames, and emits derived `task.*` events.
use std::collections::HashSet;
use std::sync::Arc;

use chrono::DateTime;
use multicc_core::{
    js::{self, JsValue as V},
    random_id::random_uuid_v4,
    session_admin as admin_rules,
    session_delivery::SYSTEM_PREFIX,
    task_domain::{board, classification, clean},
    turn_classify::{
        build_conversation_prompt, build_system_prompt, latest_anchor_message_id, parse_output,
        TurnClassifyVerdict,
    },
};
use serde_json::{json, Value};

use super::{now_ms, task_board_classify, task_routes::native as task_native, App};
use crate::ws_chat_native::{frames, lifecycle};

const CLASSIFY_MAX_TOKENS: u64 = 512;
const SCAN_BOOT_DELAY_SECS: u64 = 6;
const SCAN_INTERVAL_SECS: u64 = 60;
const SCAN_MAX_QUEUE: u64 = 20;
const SCAN_RETHROTTLE_MS: f64 = 120_000.0;
const SCAN_MAX_PER_TICK: usize = 5;
const PUSH_FALLBACK_TIMEOUT_SECS: u64 = 12;

#[derive(Debug, Clone)]
pub(crate) struct InflightEntry {
    pub job_id: String,
}

#[derive(Debug, Clone)]
pub(crate) struct TurnPushDeferral {
    pub label: String,
    pub fallback_goal: String,
}

#[derive(Debug, Clone)]
pub(crate) struct TurnClassifyTrigger {
    pub session_id: String,
    pub turn_id: Option<String>,
    pub task_id: Option<String>,
    pub anchor_message_id: Option<String>,
    pub latest_reply: Option<String>,
    pub source: &'static str,
    pub push_deferral: Option<TurnPushDeferral>,
}

#[derive(Debug)]
pub(crate) struct CommitOutcome {
    pub prev_task_state: Value,
    pub next_task_state: Value,
    pub updated_record: V,
    pub dir_id: Option<String>,
    pub task_id: Option<String>,
    pub goal: String,
    pub committed_at: f64,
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
        || record["taskExecutionSlot"] == true
}

fn is_system_injected_text(text: &str) -> bool {
    let t = text.trim();
    t.starts_with(SYSTEM_PREFIX)
        || t.starts_with("检测到任务")
        || t.starts_with("[自动恢复")
        || t.starts_with("继续：")
}

fn extract_message_text(msg: &Value) -> String {
    match &msg["content"] {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(|item| {
                item.as_str()
                    .or_else(|| item.get("text").and_then(Value::as_str))
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

#[derive(Default)]
struct HistoryContext {
    first_user_text: Option<String>,
    latest_user_id: Option<String>,
    latest_user_text: Option<String>,
    latest_assistant_id: Option<String>,
    latest_assistant_text: Option<String>,
}

fn extract_history_context(history_rows: &[Value]) -> HistoryContext {
    let mut ctx = HistoryContext::default();
    for msg in history_rows {
        let role = msg["role"].as_str().unwrap_or("");
        if role == "user" {
            let text = extract_message_text(msg);
            let trimmed = text.trim();
            if trimmed.is_empty() || is_system_injected_text(trimmed) {
                continue;
            }
            if ctx.first_user_text.is_none() {
                ctx.first_user_text = Some(trimmed.to_owned());
            }
            ctx.latest_user_id = msg["id"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            ctx.latest_user_text = Some(trimmed.to_owned());
        } else if role == "assistant"
            && msg["_interim"] != true
            && msg["error"] != true
            && msg["is_error"] != true
        {
            let text = extract_message_text(msg);
            let trimmed = text.trim();
            if trimmed.is_empty() {
                continue;
            }
            ctx.latest_assistant_id = msg["id"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            ctx.latest_assistant_text = Some(trimmed.to_owned());
        }
    }
    ctx
}

struct BoardSyncOutcome {
    resolved_id: String,
    rewritten_title: Option<(Option<String>, String)>,
    current_title: Option<String>,
    is_manual: bool,
    needs_module_classify: bool,
}

#[allow(clippy::too_many_arguments)]
fn sync_task_board_after_classify(
    root: &std::path::Path,
    task_id: &str,
    session_id: &str,
    dir_id: Option<&str>,
    goal: &str,
    committed_at: f64,
    first_user_text: Option<&str>,
    user_msg_id: Option<&str>,
    assistant_msg_id: Option<&str>,
) -> Result<Option<BoardSyncOutcome>, String> {
    if task_id.trim().is_empty() || goal.trim().is_empty() {
        return Ok(None);
    }
    let clean_goal = clean(&json!(goal), 40);
    if clean_goal.is_empty() {
        return Ok(None);
    }

    for _ in 0..5 {
        let mut board_val = task_native::read_board(root)?;
        if board_val.is_null() {
            return Ok(None);
        }
        let resolved = board::resolve(&board_val, task_id);
        if resolved.is_null() {
            return Ok(None);
        }
        let resolved_id = resolved["id"].as_str().unwrap_or("").trim().to_owned();
        if resolved_id.is_empty() {
            return Ok(None);
        }
        let should_rewrite = classification::should_rewrite_task_title(
            &board_val,
            &resolved,
            &clean_goal,
            first_user_text,
        );
        let is_manual = resolved["titleSource"] == "manual";
        let prev_title = resolved["title"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let needs_module_classify =
            classification::task_needs_module_classification(&board_val, &resolved);

        let ref_obj = json!({
            "sessionId": session_id,
            "dirId": dir_id,
            "userMsgId": user_msg_id,
            "assistantMsgId": assistant_msg_id,
            "ts": committed_at,
            "excerpt": clean(&json!(goal), 200),
        });

        let Some(task_mut) = board_val
            .get_mut("tasks")
            .and_then(Value::as_object_mut)
            .and_then(|tasks| tasks.get_mut(&resolved_id))
            .filter(|task| task.is_object())
        else {
            return Ok(None);
        };

        let mut changed = board::add_ref(task_mut, &ref_obj, &json!(committed_at), Some(200));
        let rewritten_title = if should_rewrite {
            task_mut["title"] = json!(clean_goal);
            task_mut["updatedAt"] = json!(committed_at);
            changed = true;
            Some((prev_title.clone(), clean_goal.clone()))
        } else {
            None
        };
        let current_title = task_mut["title"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        if changed {
            match task_native::persist(root, &mut board_val) {
                Ok(()) => {}
                Err(error) if error == "TASK_BOARD_REVISION_CONFLICT" => continue,
                Err(error) => return Err(error),
            }
        }

        return Ok(Some(BoardSyncOutcome {
            resolved_id,
            rewritten_title,
            current_title,
            is_manual,
            needs_module_classify,
        }));
    }
    Err("TASK_BOARD_REVISION_CONFLICT".into())
}

fn fire_fallback_push(
    app: &Arc<App>,
    session_id: &str,
    turn_id: Option<&str>,
    deferral: &TurnPushDeferral,
) {
    let body = deferral.fallback_goal.trim();
    super::web_push::turn_notification_with(
        app,
        &super::web_push::TurnNotificationSpec {
            session_id,
            label: &deferral.label,
            classify_state: "D",
            goal_state: None,
            body: (!body.is_empty()).then_some(body),
            turn_id,
            error_category: None,
            bypass_cooldown: false,
        },
    );
}

/// Run one turn classification against `app.aux_jobs` and commit the verdict
/// if the session has not moved on in the meantime.
pub(crate) async fn run_turn_classify(app: Arc<App>, trigger: TurnClassifyTrigger) {
    let session_id = trigger.session_id.clone();
    let Some(aux) = app.aux_jobs.get().cloned() else {
        if let Some(deferral) = trigger.push_deferral.as_ref() {
            fire_fallback_push(&app, &session_id, trigger.turn_id.as_deref(), deferral);
        }
        return;
    };
    let Ok(record) = lifecycle::read_record(&app, &session_id).await else {
        if let Some(deferral) = trigger.push_deferral.as_ref() {
            fire_fallback_push(&app, &session_id, trigger.turn_id.as_deref(), deferral);
        }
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
        if let Some(deferral) = trigger.push_deferral.as_ref() {
            fire_fallback_push(&app, &session_id, trigger.turn_id.as_deref(), deferral);
        }
        return;
    };
    let history_ctx = extract_history_context(&history_rows);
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
    let task_id = trigger
        .task_id
        .clone()
        .or_else(|| {
            record["taskBoundTaskId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
        .or_else(|| {
            task_state["taskId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        });
    let Ok(job_id) = random_uuid_v4() else {
        if let Some(deferral) = trigger.push_deferral.as_ref() {
            fire_fallback_push(&app, &session_id, trigger.turn_id.as_deref(), deferral);
        }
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

    if let (Some(deferral), Some(turn_id)) =
        (trigger.push_deferral.as_ref(), trigger.turn_id.as_deref())
    {
        let timer_app = app.clone();
        let timer_sid = session_id.clone();
        let timer_tid = turn_id.to_owned();
        let timer_job = job_id.clone();
        let timer_def = deferral.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(PUSH_FALLBACK_TIMEOUT_SECS)).await;
            if super::web_push::has_notified_turn(&timer_app, &timer_sid, &timer_tid) {
                return;
            }
            let still_current = {
                let inflight = timer_app.inflight_classify.lock().await;
                inflight
                    .get(&timer_sid)
                    .is_some_and(|entry| entry.job_id == timer_job)
            };
            if still_current {
                fire_fallback_push(&timer_app, &timer_sid, Some(&timer_tid), &timer_def);
            }
        });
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
        let effective_task_id = task_id.clone().or(committed.task_id.clone());
        let mut board_classify_trigger = None;

        if !committed.goal.is_empty() {
            if let Some(tid) = effective_task_id.as_deref() {
                let root = app.data_root.clone();
                let tid_owned = tid.to_owned();
                let sid_owned = session_id.clone();
                let dir_owned = committed.dir_id.clone();
                let goal_owned = committed.goal.clone();
                let first_user_owned = history_ctx.first_user_text.clone();
                let user_msg_owned = history_ctx.latest_user_id.clone();
                let assistant_msg_owned = history_ctx.latest_assistant_id.clone();
                let committed_at = committed.committed_at;
                let sync_res = tokio::task::spawn_blocking(move || {
                    sync_task_board_after_classify(
                        &root,
                        &tid_owned,
                        &sid_owned,
                        dir_owned.as_deref(),
                        &goal_owned,
                        committed_at,
                        first_user_owned.as_deref(),
                        user_msg_owned.as_deref(),
                        assistant_msg_owned.as_deref(),
                    )
                })
                .await;
                match sync_res {
                    Ok(Ok(Some(board_sync))) => {
                        if let Some((prev_title, new_title)) = board_sync.rewritten_title {
                            if let Err(error) = task_native::sync_auto_title(
                                &app,
                                &board_sync.resolved_id,
                                &new_title,
                                prev_title.as_deref(),
                                history_ctx.first_user_text.as_deref(),
                            )
                            .await
                            {
                                eprintln!(
                                    "[multicc-gateway] turn_classify title sync ({}): {error}",
                                    board_sync.resolved_id
                                );
                            }
                        } else if !board_sync.is_manual {
                            if let Some(title) = board_sync
                                .current_title
                                .as_deref()
                                .filter(|t| !classification::is_placeholder_title(t))
                            {
                                let _ = task_native::sync_auto_title(
                                    &app,
                                    &board_sync.resolved_id,
                                    title,
                                    None,
                                    history_ctx.first_user_text.as_deref(),
                                )
                                .await;
                            }
                        }
                        if board_sync.needs_module_classify {
                            board_classify_trigger =
                                Some(task_board_classify::BoardClassifyTrigger {
                                    task_id: board_sync.resolved_id,
                                    session_id: session_id.clone(),
                                    dir_id: committed.dir_id.clone(),
                                    user_text: history_ctx
                                        .latest_user_text
                                        .clone()
                                        .or_else(|| history_ctx.first_user_text.clone())
                                        .unwrap_or_else(|| committed.goal.clone()),
                                    reply_text: history_ctx
                                        .latest_assistant_text
                                        .clone()
                                        .or_else(|| trigger.latest_reply.clone())
                                        .unwrap_or_default(),
                                    user_msg_id: history_ctx.latest_user_id.clone(),
                                    assistant_msg_id: history_ctx.latest_assistant_id.clone(),
                                    ts: committed.committed_at,
                                });
                        }
                    }
                    Ok(Ok(None)) => {}
                    Ok(Err(error)) => {
                        eprintln!("[multicc-gateway] turn_classify board sync ({tid}): {error}");
                    }
                    Err(error) => {
                        eprintln!(
                            "[multicc-gateway] turn_classify board sync join ({tid}): {error}"
                        );
                    }
                }
            }

            if let Some(dir) = committed.dir_id.clone() {
                let workspace = app.workspace_stream.clone();
                let root = app.data_root.clone();
                let sid = session_id.clone();
                let summary = committed.goal.clone();
                let ts = committed.committed_at;
                let _ = tokio::task::spawn_blocking(move || {
                    super::workspace_stream::append(
                        &workspace,
                        &root,
                        &dir,
                        json!({
                            "type": "summary",
                            "sessionId": sid,
                            "summary": summary,
                            "ts": ts,
                        }),
                    )
                })
                .await;
            }
        }

        let _ = super::air_routes::native::refresh_after_write(&app).await;
        let emitted = super::standalone_events::emit_task_state_changes(
            &app,
            &session_id,
            committed.dir_id.as_deref(),
            Some(&committed.prev_task_state),
            Some(&committed.next_task_state),
        )
        .await;
        if emitted.iter().any(|kind| kind == "task.achieved") {
            super::memory_auto::enqueue_employee_distill(Arc::clone(&app), session_id.clone());
        }
        app.native_chat.publish(
            &session_id,
            frames::task_state_payload_from_record(&committed.updated_record),
            false,
        );

        if let Some(bc_trigger) = board_classify_trigger {
            task_board_classify::spawn_classify(app.clone(), bc_trigger);
        }

        if committed.next_task_state["classifyState"] == "D" {
            let goal = committed.next_task_state["goal"]
                .as_str()
                .unwrap_or("")
                .trim()
                .to_owned();
            let goal_state = committed.next_task_state["goalState"]
                .as_str()
                .map(str::trim)
                .filter(|s| matches!(*s, "achieved" | "interact"))
                .map(str::to_owned);
            let resolved_task_id = committed.next_task_state["taskId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or(task_id);
            let root = app.data_root.clone();
            let short_code = tokio::task::spawn_blocking(move || {
                lifecycle::task_short_code(&root, resolved_task_id.as_deref()).unwrap_or_default()
            })
            .await
            .unwrap_or_default();
            let (notify_js, notify_json) = frames::notify_frame(
                "succeeded",
                &goal,
                Some("D"),
                goal_state.as_deref(),
                &short_code,
                None,
            );
            app.native_chat.publish(&session_id, notify_js, false);
            super::workspace_stream::mirror_notify(
                &app,
                committed.dir_id.as_deref(),
                &session_id,
                &notify_json,
            )
            .await;
            if let Some(deferral) = trigger.push_deferral.as_ref() {
                let body_text = if !goal.is_empty() {
                    Some(goal.as_str())
                } else {
                    let fb = deferral.fallback_goal.trim();
                    (!fb.is_empty()).then_some(fb)
                };
                super::web_push::turn_notification_with(
                    &app,
                    &super::web_push::TurnNotificationSpec {
                        session_id: &session_id,
                        label: &deferral.label,
                        classify_state: "D",
                        goal_state: goal_state.as_deref(),
                        body: body_text,
                        turn_id: trigger.turn_id.as_deref(),
                        error_category: None,
                        bypass_cooldown: false,
                    },
                );
            }
        } else if let Some(deferral) = trigger.push_deferral.as_ref() {
            fire_fallback_push(&app, &session_id, trigger.turn_id.as_deref(), deferral);
        }
    } else if let Some(deferral) = trigger.push_deferral.as_ref() {
        fire_fallback_push(&app, &session_id, trigger.turn_id.as_deref(), deferral);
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

#[derive(Debug, Clone, PartialEq)]
struct ScanCandidate {
    session_id: String,
    task_id: Option<String>,
    reference_ts: f64,
}

fn parse_timestamp_ms(value: &Value) -> f64 {
    if let Some(n) = value.as_f64().filter(|n| n.is_finite() && *n > 0.0) {
        return n;
    }
    if let Some(s) = value.as_str().map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
            return dt.timestamp_millis() as f64;
        }
    }
    0.0
}

fn is_goal_resolved_text(value: &Value) -> bool {
    let goal = value.as_str().unwrap_or("").trim();
    !goal.is_empty()
        && !classification::is_placeholder_title(goal)
        && !is_system_injected_text(goal)
        && !goal.starts_with('<')
        && !goal.starts_with("\"<")
}

fn last_classify_timestamp(task_state: &Value) -> f64 {
    let mut latest = task_state
        .get("classifyUpdatedAt")
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite() && *n > 0.0)
        .unwrap_or(0.0);
    if let Some(history) = task_state.get("classifyHistory").and_then(Value::as_array) {
        for item in history {
            if let Some(at) = item
                .get("at")
                .and_then(Value::as_f64)
                .filter(|n| n.is_finite() && *n > 0.0)
            {
                if at > latest {
                    latest = at;
                }
            }
        }
    }
    latest
}

fn select_scan_candidates(
    records: &[Value],
    inflight: &HashSet<String>,
    now_ms: f64,
) -> Vec<ScanCandidate> {
    let mut candidates = Vec::new();
    for record in records {
        if !record.is_object() || is_system_session(record) {
            continue;
        }
        if record["kind"].as_str() != Some("chat") {
            continue;
        }
        if record
            .get("experimentalMode")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
        {
            continue;
        }
        let Some(sid) = record["id"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if inflight.contains(sid) {
            continue;
        }
        let ts = record.get("taskState").unwrap_or(&Value::Null);
        let classify_state = ts["classifyState"].as_str().unwrap_or("").trim();
        if classify_state == "P" {
            continue;
        }
        if classify_state == "E"
            && ts
                .get("cancelledAt")
                .and_then(Value::as_f64)
                .is_some_and(|n| n > 0.0)
        {
            continue;
        }
        let last_classified = last_classify_timestamp(ts);
        if last_classified > 0.0 && (now_ms - last_classified) < SCAN_RETHROTTLE_MS {
            continue;
        }
        let goal_ok = is_goal_resolved_text(&ts["goal"]);
        let has_goal_state = ts["goalState"]
            .as_str()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());
        let non_d_settled = !classify_state.is_empty() && classify_state != "D";
        if goal_ok && ts["taskIdentityPending"] != true && (has_goal_state || non_d_settled) {
            continue;
        }

        let reference_ts = [
            parse_timestamp_ms(&ts["lastTurnEndedAt"]),
            parse_timestamp_ms(&ts["endedAt"]),
            parse_timestamp_ms(&ts["lastSummaryAt"]),
            parse_timestamp_ms(&record["lastActivity"]),
            parse_timestamp_ms(&record["lastWorkAt"]),
            last_classified,
        ]
        .into_iter()
        .find(|n| *n > 0.0)
        .unwrap_or(0.0);

        let task_id = record["taskBoundTaskId"]
            .as_str()
            .or_else(|| ts["taskId"].as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        candidates.push(ScanCandidate {
            session_id: sid.to_owned(),
            task_id,
            reference_ts,
        });
    }

    candidates.sort_by(|a, b| {
        b.reference_ts
            .total_cmp(&a.reference_ts)
            .then_with(|| a.session_id.cmp(&b.session_id))
    });
    candidates
}

/// Run a single periodic `scanAndReclassify` pass, returning how many sessions
/// were enqueued.
pub(crate) async fn run_periodic_scan_once(app: &Arc<App>) -> usize {
    let Some(aux) = app.aux_jobs.get().cloned() else {
        return 0;
    };
    if super::aux_transport::status_summary(&app.data_root)["configured"] != true {
        return 0;
    }
    let queue_depth = aux
        .status()
        .ok()
        .and_then(|s| s["queueDepth"].as_u64())
        .unwrap_or(u64::MAX);
    if queue_depth >= SCAN_MAX_QUEUE {
        return 0;
    }
    let Ok(owner) = app.session_records() else {
        return 0;
    };
    let Ok(Ok(records)) = tokio::task::spawn_blocking(move || {
        owner.read(|tables| {
            tables
                .sessions
                .values()
                .map(js::to_serde)
                .collect::<Vec<Value>>()
        })
    })
    .await
    else {
        return 0;
    };
    let inflight: HashSet<String> = {
        let guard = app.inflight_classify.lock().await;
        guard.keys().cloned().collect()
    };
    let candidates = select_scan_candidates(&records, &inflight, now_ms() as f64);

    let mut enqueued = 0usize;
    for candidate in candidates {
        if enqueued >= SCAN_MAX_PER_TICK {
            break;
        }
        let depth = aux
            .status()
            .ok()
            .and_then(|s| s["queueDepth"].as_u64())
            .unwrap_or(u64::MAX);
        if depth >= SCAN_MAX_QUEUE {
            break;
        }
        let live = lifecycle::live(app, &candidate.session_id).await;
        if live["streaming"] == true || live["working"] == true {
            continue;
        }
        let Ok(history) = lifecycle::read_history(app, &candidate.session_id).await else {
            continue;
        };
        let rows = Value::Array(history.iter().map(js::to_serde).collect());
        let latest_reply = admin_rules::latest_string_assistant(&rows, 20);
        if latest_reply.trim().is_empty() {
            continue;
        }
        spawn_turn_classify(
            app.clone(),
            TurnClassifyTrigger {
                session_id: candidate.session_id,
                turn_id: None,
                task_id: candidate.task_id,
                anchor_message_id: None,
                latest_reply: Some(latest_reply),
                source: "scan",
                push_deferral: None,
            },
        );
        enqueued += 1;
    }
    enqueued
}

/// Start the periodic `scanAndReclassify` background worker in `--no-node` mode:
/// waits 6s after boot, then ticks every 60s.
pub(crate) fn start_periodic_scan(app: Arc<App>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(SCAN_BOOT_DELAY_SECS)).await;
        let mut interval =
            tokio::time::interval(std::time::Duration::from_secs(SCAN_INTERVAL_SECS));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            let _ = run_periodic_scan_once(&app).await;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn select_scan_candidates_filters_and_sorts_newest_first() {
        let now = 1_700_000_500_000.0;
        let records = vec![
            // System / non-chat sessions are skipped
            json!({"id": "aux-1", "type": "aux", "kind": "chat"}),
            json!({"id": "gw-1", "type": "gateway", "kind": "chat"}),
            json!({"id": "term-1", "kind": "terminal"}),
            json!({"id": "slot-1", "kind": "chat", "taskExecutionSlot": true}),
            // Active / cancelled / recently classified / already resolved are skipped
            json!({"id": "active-p", "kind": "chat", "taskState": {"classifyState": "P"}}),
            json!({"id": "cancelled-e", "kind": "chat", "taskState": {"classifyState": "E", "cancelledAt": now - 500_000.0}}),
            json!({"id": "recent-updated", "kind": "chat", "taskState": {"classifyState": "D", "classifyUpdatedAt": now - 60_000.0}}),
            json!({"id": "recent-history", "kind": "chat", "taskState": {"classifyState": "D", "classifyHistory": [{"at": now - 30_000.0}]}}),
            json!({"id": "resolved-d", "kind": "chat", "taskState": {"classifyState": "D", "goal": "完成任务", "goalState": "achieved"}}),
            json!({"id": "resolved-w", "kind": "chat", "taskState": {"classifyState": "W", "goal": "等待确认"}}),
            // Eligible: D with goal but missing goalState (older)
            json!({"id": "need-goal-state", "kind": "chat", "taskBoundTaskId": "tsk_a", "taskState": {"classifyState": "D", "goal": "老目标", "goalState": null, "lastTurnEndedAt": now - 300_000.0}}),
            // Eligible: D with empty goal (newest)
            json!({"id": "need-goal-newest", "kind": "chat", "taskBoundTaskId": "tsk_b", "taskState": {"classifyState": "D", "goal": "", "endedAt": now - 150_000.0}}),
            // Eligible: W with placeholder goal (middle via lastActivity ISO)
            json!({"id": "need-goal-mid", "kind": "chat", "lastActivity": "2023-11-14T22:18:00.000Z", "taskState": {"classifyState": "W", "goal": "待命名任务"}}),
            // In-flight session is skipped
            json!({"id": "inflight-1", "kind": "chat", "taskState": {"classifyState": "D", "goal": ""}}),
        ];
        let inflight = HashSet::from(["inflight-1".to_owned()]);
        let picked = select_scan_candidates(&records, &inflight, now);
        let ids: Vec<&str> = picked.iter().map(|c| c.session_id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["need-goal-newest", "need-goal-mid", "need-goal-state"]
        );
        assert_eq!(picked[0].task_id.as_deref(), Some("tsk_b"));
        assert_eq!(picked[2].task_id.as_deref(), Some("tsk_a"));
    }
}

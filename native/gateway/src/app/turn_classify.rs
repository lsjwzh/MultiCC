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
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use chrono::DateTime;
use multicc_core::{
    chat_history_cache::{file_stamp, latest_string_assistant, FileStamp},
    js::{self, JsValue as V},
    random_id::random_uuid_v4,
    session_delivery::SYSTEM_PREFIX,
    task_domain::{board, classification, clean, num},
    turn_classify::{
        build_conversation_prompt, build_system_prompt_with_topics, latest_anchor_message_id,
        parse_output, TurnClassifyVerdict,
    },
};
use serde_json::{json, Value};

use super::{now_ms, task_board_classify, task_routes::native as task_native, App};
use crate::ws_chat_native::{frames, lifecycle};

const CLASSIFY_MAX_TOKENS: u64 = 4096;
const SCAN_BOOT_DELAY_SECS: u64 = 6;
const SCAN_INTERVAL_SECS: u64 = 60;
const SCAN_MAX_QUEUE: u64 = 20;
const SCAN_RETHROTTLE_MS: f64 = 120_000.0;
const SCAN_MAX_AGE_MS: f64 = 7.0 * 86_400_000.0;
const SCAN_MAX_PER_TICK: usize = 5;
const PUSH_FALLBACK_TIMEOUT_SECS: u64 = 12;
const REF_TS_POLLUTION_DRIFT_MS: f64 = 600_000.0;
const UPDATED_AT_MATCH_WINDOW_MS: f64 = 300_000.0;

#[derive(Debug, Clone)]
pub(crate) struct InflightEntry {
    pub job_id: String,
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ScanCooldownEntry {
    pub last_attempt_ms: f64,
    pub failures: u32,
}

impl ScanCooldownEntry {
    fn cooldown_ms(self) -> f64 {
        match self.failures {
            0 => SCAN_RETHROTTLE_MS,
            1 => 10.0 * 60_000.0,
            2 => 60.0 * 60_000.0,
            _ => 24.0 * 3_600_000.0,
        }
    }

    fn is_cooling_down(self, now_ms: f64) -> bool {
        self.last_attempt_ms > 0.0 && (now_ms - self.last_attempt_ms) < self.cooldown_ms()
    }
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
    pub topic: Option<String>,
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
    latest_user_ts: Option<f64>,
    latest_assistant_id: Option<String>,
    latest_assistant_text: Option<String>,
    latest_assistant_ts: Option<f64>,
    latest_message_ts: Option<f64>,
}

impl HistoryContext {
    fn effective_message_ts(&self) -> Option<f64> {
        match (self.latest_assistant_ts, self.latest_user_ts) {
            (Some(a), Some(u)) => Some(a.max(u)),
            (Some(a), None) => Some(a),
            (None, Some(u)) => Some(u),
            (None, None) => self.latest_message_ts,
        }
        .filter(|n| n.is_finite() && *n > 0.0)
    }
}

fn message_timestamp_ms(msg: &Value) -> Option<f64> {
    for key in ["ts", "timestamp", "createdAt"] {
        let ts = parse_timestamp_ms(&msg[key]);
        if ts > 0.0 {
            return Some(ts);
        }
    }
    None
}

fn record_activity_timestamp_ms(record: &Value) -> Option<f64> {
    let ts = record.get("taskState").unwrap_or(&Value::Null);
    [
        parse_timestamp_ms(&ts["lastTurnEndedAt"]),
        parse_timestamp_ms(&ts["endedAt"]),
        parse_timestamp_ms(&record["lastWorkAt"]),
        parse_timestamp_ms(&record["lastActivity"]),
    ]
    .into_iter()
    .find(|n| *n > 0.0)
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
            if let Some(ts) = message_timestamp_ms(msg) {
                ctx.latest_user_ts = Some(ts);
                ctx.latest_message_ts = Some(ctx.latest_message_ts.map_or(ts, |prev| prev.max(ts)));
            }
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
            if let Some(ts) = message_timestamp_ms(msg) {
                ctx.latest_assistant_ts = Some(ts);
                ctx.latest_message_ts = Some(ctx.latest_message_ts.map_or(ts, |prev| prev.max(ts)));
            }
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
    topic: Option<&str>,
    committed_at: f64,
    activity_ts: Option<f64>,
    preserve_activity: bool,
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

        let Some(task_mut) = board_val
            .get_mut("tasks")
            .and_then(Value::as_object_mut)
            .and_then(|tasks| tasks.get_mut(&resolved_id))
            .filter(|task| task.is_object())
        else {
            return Ok(None);
        };

        let prev_updated_at = task_mut["updatedAt"].clone();
        let prev_status = task_mut["status"].clone();
        let prev_workflow_stage = task_mut["workflowStage"].clone();
        let existing_max_ref_ts = task_mut["refs"]
            .as_array()
            .map(|refs| refs.iter().map(|r| num(&r["ts"])).fold(0.0_f64, f64::max))
            .unwrap_or(0.0);
        // Never stamp wall-clock `now` onto historical message refs: use the
        // actual message timestamp when available, and on background/manual
        // reclassification fall back to the task's existing activity timestamp.
        let resolved_ref_ts = activity_ts
            .filter(|n| n.is_finite() && *n > 0.0)
            .unwrap_or_else(|| {
                if !preserve_activity {
                    committed_at
                } else if existing_max_ref_ts > 0.0 {
                    existing_max_ref_ts
                } else if num(&prev_updated_at) > 0.0 {
                    num(&prev_updated_at)
                } else {
                    num(&task_mut["createdAt"])
                }
            });

        let ref_obj = json!({
            "sessionId": session_id,
            "dirId": dir_id,
            "userMsgId": user_msg_id,
            "assistantMsgId": assistant_msg_id,
            "ts": resolved_ref_ts,
            "excerpt": clean(&json!(goal), 200),
        });

        let mut changed = board::add_ref(task_mut, &ref_obj, &json!(resolved_ref_ts), Some(200));
        // One board commit for the title and its topic. On a revision retry
        // keep the first accepted assignment, even if task_tag renamed it.
        if task_mut["status"] != "archived"
            && task_mut["deleting"] != true
            && classification::topic_name(task_mut["aiTopic"].as_str().unwrap_or("")).is_none()
        {
            if let Some(name) = topic {
                task_mut["aiTopic"] = json!(name);
                changed = true;
            }
        }
        let rewritten_title = if should_rewrite {
            task_mut["title"] = json!(clean_goal);
            if !preserve_activity {
                let target_updated = num(&prev_updated_at).max(resolved_ref_ts);
                if target_updated > 0.0 {
                    task_mut["updatedAt"] = json!(target_updated);
                }
            }
            changed = true;
            Some((prev_title.clone(), clean_goal.clone()))
        } else {
            None
        };
        if preserve_activity {
            // Background scan / manual reclassify is not a new conversation
            // turn: preserve existing updatedAt and do not reopen done tasks.
            if num(&prev_updated_at) > 0.0 {
                task_mut["updatedAt"] = prev_updated_at;
            }
            if prev_status == "done" {
                task_mut["status"] = prev_status;
                task_mut["workflowStage"] = prev_workflow_stage;
            }
        } else {
            let target_updated = num(&prev_updated_at).max(resolved_ref_ts);
            if target_updated > 0.0 {
                task_mut["updatedAt"] = json!(target_updated);
            }
        }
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
    let record_activity_ts = record_activity_timestamp_ms(&record);
    let activity_ts = history_ctx.effective_message_ts().or(record_activity_ts);
    let is_scan = trigger.source == "scan";
    let preserve_activity = trigger.source != "turn-end";
    let prior_goal = task_state["goal"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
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
    let search_user = history_ctx
        .latest_user_text
        .clone()
        .or_else(|| history_ctx.first_user_text.clone())
        .unwrap_or_default();
    let search_reply = history_ctx
        .latest_assistant_text
        .clone()
        .or_else(|| trigger.latest_reply.clone())
        .unwrap_or_default();
    let (related_tasks, topic_names) =
        if task_id.is_some() || !search_user.is_empty() || !search_reply.is_empty() {
            let root = app.data_root.clone();
            let sid = session_id.clone();
            let exclude: Vec<String> = task_id.iter().cloned().collect();
            tokio::task::spawn_blocking(move || {
                let Ok(board_val) = task_native::read_board(&root) else {
                    return (Vec::new(), None);
                };
                let related = task_board_classify::related_tasks_for_turn(
                    &root,
                    &board_val,
                    &sid,
                    &search_user,
                    &search_reply,
                    &exclude,
                );
                let names = exclude.first().and_then(|id| {
                    super::air_routes::native::topics::naming_candidates(
                        &root, &board_val, id, &related,
                    )
                });
                (related, names)
            })
            .await
            .unwrap_or_default()
        } else {
            (Vec::new(), None)
        };
    let mut system_prompt =
        build_system_prompt_with_topics(prior_goal.as_deref(), topic_names.as_deref());
    if let Some(related_section) = task_board_classify::format_related_tasks_section(&related_tasks)
    {
        system_prompt.push_str("\n\n");
        system_prompt.push_str(&related_section);
    }
    let related_task_ids: Vec<&str> = related_tasks
        .iter()
        .map(|cand| cand.task_id.as_str())
        .collect();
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
            "relatedTaskIds": related_task_ids,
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

    if is_scan {
        if let Ok(mut guard) = app.scan_classify_cooldown.lock() {
            if outcome.is_some() {
                guard.remove(&session_id);
            } else {
                let entry = guard.entry(session_id.clone()).or_default();
                entry.last_attempt_ms = now_ms() as f64;
                entry.failures = entry.failures.saturating_add(1);
            }
        }
    } else if let Ok(mut guard) = app.scan_classify_cooldown.lock() {
        // Fresh turn-end or manual classify supersedes prior scan failure backoff.
        guard.remove(&session_id);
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
                let topic = topic_names.and_then(|names| {
                    let proposed = committed.topic.as_ref()?;
                    let key = proposed.to_lowercase();
                    Some(
                        names
                            .into_iter()
                            .find(|name| name.to_lowercase() == key)
                            .unwrap_or_else(|| proposed.clone()),
                    )
                });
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
                        topic.as_deref(),
                        committed_at,
                        activity_ts,
                        preserve_activity,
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
                                    ts: activity_ts.unwrap_or(0.0),
                                    preserve_activity,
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

            if !is_scan {
                if let Some(dir) = committed.dir_id.clone() {
                    let workspace = app.workspace_stream.clone();
                    let root = app.data_root.clone();
                    let sid = session_id.clone();
                    let summary = committed.goal.clone();
                    let ts = activity_ts.unwrap_or(committed.committed_at);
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
        }

        let _ = super::air_routes::native::refresh_after_write(&app).await;
        if !is_scan {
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
                if let Some(tid) = committed.next_task_state["taskId"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                {
                    let app_for_task = Arc::clone(&app);
                    let sid = session_id.clone();
                    let tid = tid.to_owned();
                    let title = committed.next_task_state["goal"]
                        .as_str()
                        .unwrap_or("")
                        .trim()
                        .to_owned();
                    tokio::spawn(async move {
                        let _ = super::memory_auto::enqueue_task_memory_distill(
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
        app.native_chat.publish(
            &session_id,
            frames::task_state_payload_from_record(&committed.updated_record),
            false,
        );

        if let Some(bc_trigger) = board_classify_trigger {
            task_board_classify::spawn_classify(app.clone(), bc_trigger);
        }

        if !is_scan && committed.next_task_state["classifyState"] == "D" {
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
    activity_ts: f64,
    last_classified: f64,
}

#[derive(Default)]
struct ScanCache {
    revision: multicc_core::session_records::RecordRevision,
    candidates: Vec<ScanCandidate>,
    no_reply: HashMap<String, FileStamp>,
}

// Only cache a successful negative result for the exact transcript revision.
// Errors are retryable and the cache never retains reply text or tool output.
fn scan_reply(
    path: &std::path::Path,
    previous: Option<FileStamp>,
) -> std::io::Result<(String, Option<FileStamp>)> {
    let before = file_stamp(path)?;
    if previous == Some(before) {
        return Ok((String::new(), previous));
    }
    let reply = latest_string_assistant(path, 20)?;
    let empty = reply.trim().is_empty() && file_stamp(path)? == before;
    Ok((reply, empty.then_some(before)))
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

fn scan_candidates(records: impl Iterator<Item = Value>) -> Vec<ScanCandidate> {
    let mut candidates = Vec::new();
    for record in records {
        if !record.is_object() || is_system_session(&record) {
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
        let goal_ok = is_goal_resolved_text(&ts["goal"]);
        let has_goal_state = ts["goalState"]
            .as_str()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());
        let non_d_settled = !classify_state.is_empty() && classify_state != "D";
        if goal_ok && ts["taskIdentityPending"] != true && (has_goal_state || non_d_settled) {
            continue;
        }

        let activity_ts = record_activity_timestamp_ms(&record)
            .or_else(|| {
                let created = parse_timestamp_ms(&record["createdAt"]);
                (created > 0.0).then_some(created)
            })
            .unwrap_or(0.0);
        let reference_ts = [
            activity_ts,
            parse_timestamp_ms(&ts["lastSummaryAt"]),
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
            activity_ts,
            last_classified,
        });
    }

    candidates.sort_by(|a, b| {
        b.reference_ts
            .total_cmp(&a.reference_ts)
            .then_with(|| a.session_id.cmp(&b.session_id))
    });
    candidates
}

fn select_scan_candidates<'a>(
    candidates: &'a [ScanCandidate],
    inflight: &HashSet<String>,
    cooldowns: &HashMap<String, ScanCooldownEntry>,
    now: f64,
) -> Vec<&'a ScanCandidate> {
    candidates
        .iter()
        .filter(|c| {
            !inflight.contains(&c.session_id)
                && !cooldowns
                    .get(&c.session_id)
                    .is_some_and(|entry| entry.is_cooling_down(now))
                && (c.last_classified <= 0.0 || now - c.last_classified >= SCAN_RETHROTTLE_MS)
                && (c.activity_ts <= 0.0 || now - c.activity_ts <= SCAN_MAX_AGE_MS)
        })
        .collect()
}

/// Run a single periodic `scanAndReclassify` pass, returning how many sessions
/// were enqueued.
async fn run_periodic_scan_once(app: &Arc<App>, cache: &mut ScanCache) -> usize {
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
    // Hold only compact candidate facts between ticks. Timers, live state and
    // cooldowns are always rechecked, even if no session was edited.
    let previous = std::mem::take(cache);
    let Ok(Ok(next)) = tokio::task::spawn_blocking(move || {
        let records = owner.snapshot()?.sessions;
        if previous.revision.matches(&records) {
            return Ok::<_, String>(previous);
        }
        let candidates = scan_candidates(records.values().map(js::to_serde));
        Ok(ScanCache {
            revision: records.revision(),
            no_reply: candidates
                .iter()
                .filter_map(|c| {
                    previous
                        .no_reply
                        .get(&c.session_id)
                        .map(|stamp| (c.session_id.clone(), *stamp))
                })
                .collect(),
            candidates,
        })
    })
    .await
    else {
        return 0;
    };
    *cache = next;
    let inflight: HashSet<String> = {
        let guard = app.inflight_classify.lock().await;
        guard.keys().cloned().collect()
    };
    let cooldowns: HashMap<String, ScanCooldownEntry> = app
        .scan_classify_cooldown
        .lock()
        .map(|guard| guard.clone())
        .unwrap_or_default();
    let scan_now = now_ms() as f64;
    let candidates = select_scan_candidates(&cache.candidates, &inflight, &cooldowns, scan_now);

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
        if lifecycle::check_id(&candidate.session_id).is_err() {
            continue;
        }
        let path = multicc_core::chat_history_file::transcript_path(
            &app.data_root.join("chat_history"),
            &candidate.session_id,
        );
        let previous = cache.no_reply.get(&candidate.session_id).copied();
        let Ok(Ok((latest_reply, empty))) =
            tokio::task::spawn_blocking(move || scan_reply(&path, previous)).await
        else {
            cache.no_reply.remove(&candidate.session_id);
            continue;
        };
        if let Some(stamp) = empty {
            cache.no_reply.insert(candidate.session_id.clone(), stamp);
            continue;
        }
        cache.no_reply.remove(&candidate.session_id);
        if latest_reply.trim().is_empty() {
            continue;
        }
        if let Ok(mut guard) = app.scan_classify_cooldown.lock() {
            guard
                .entry(candidate.session_id.clone())
                .or_default()
                .last_attempt_ms = scan_now;
        }
        spawn_turn_classify(
            app.clone(),
            TurnClassifyTrigger {
                session_id: candidate.session_id.clone(),
                turn_id: None,
                task_id: candidate.task_id.clone(),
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

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct TranscriptMsgStamp {
    id: Option<String>,
    ts: Option<Value>,
    timestamp: Option<Value>,
    created_at: Option<Value>,
}

fn load_transcript_message_timestamps(
    history_dir: &std::path::Path,
    session_id: &str,
    needed_ids: &HashSet<String>,
) -> HashMap<String, f64> {
    let mut found = HashMap::new();
    if needed_ids.is_empty()
        || multicc_core::chat_history_file::safe_stem(session_id.encode_utf16()) != session_id
    {
        return found;
    }
    let path = multicc_core::chat_history_file::transcript_path(history_dir, session_id);
    let Ok(file) = std::fs::File::open(path) else {
        return found;
    };
    let mut reader = std::io::BufReader::new(file);
    let mut line = String::new();
    loop {
        line.clear();
        match std::io::BufRead::read_line(&mut reader, &mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => break,
        }
        let trimmed = line.trim_start_matches('\u{feff}').trim();
        if trimmed.is_empty() || !trimmed.starts_with('{') {
            continue;
        }
        let Ok(stamp) = serde_json::from_str::<TranscriptMsgStamp>(trimmed) else {
            continue;
        };
        let Some(id) = stamp.id.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        if !needed_ids.contains(id) {
            continue;
        }
        let ts = [stamp.ts, stamp.timestamp, stamp.created_at]
            .into_iter()
            .flatten()
            .map(|v| parse_timestamp_ms(&v))
            .find(|n| *n > 0.0)
            .unwrap_or(0.0);
        if ts > 0.0 {
            found.insert(id.to_owned(), ts);
            if found.len() >= needed_ids.len() {
                break;
            }
        }
    }
    found
}

/// Repair historical `task_board.json` refs whose `ts` was stamped with
/// wall-clock `now` by retroactive classification (more than 10 minutes ahead
/// of the referenced message's actual transcript timestamp), and restore
/// `task.updatedAt` when it matches the polluted ref timestamp.
///
/// Idempotent and revision-safe; returns `(repaired_tasks, repaired_refs)`.
pub(crate) fn repair_polluted_ref_timestamps(
    root: &std::path::Path,
) -> Result<(usize, usize), String> {
    let history_dir = root.join("chat_history");
    if !history_dir.is_dir() {
        return Ok((0, 0));
    }
    let mut msg_ts_cache: HashMap<String, HashMap<String, f64>> = HashMap::new();
    let mut loaded_sessions: HashSet<String> = HashSet::new();

    for _ in 0..5 {
        let mut board_val = task_native::read_board(root)?;
        let Some(tasks) = board_val.get_mut("tasks").and_then(Value::as_object_mut) else {
            return Ok((0, 0));
        };

        // First pass: collect needed message IDs per session not yet scanned.
        let mut needed_by_session: HashMap<String, HashSet<String>> = HashMap::new();
        for task in tasks.values() {
            let Some(refs) = task.get("refs").and_then(Value::as_array) else {
                continue;
            };
            for r in refs {
                let Some(sid) = r["sessionId"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                if loaded_sessions.contains(sid) || num(&r["ts"]) <= 0.0 {
                    continue;
                }
                for key in ["assistantMsgId", "userMsgId"] {
                    if let Some(mid) = r[key].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        needed_by_session
                            .entry(sid.to_owned())
                            .or_default()
                            .insert(mid.to_owned());
                    }
                }
            }
        }
        for (sid, needed) in needed_by_session {
            let loaded = load_transcript_message_timestamps(&history_dir, &sid, &needed);
            loaded_sessions.insert(sid.clone());
            msg_ts_cache.entry(sid).or_default().extend(loaded);
        }

        // Second pass: repair refs that drift > 10 minutes past their transcript message ts.
        let mut repaired_tasks = 0usize;
        let mut repaired_refs = 0usize;
        for task in tasks.values_mut() {
            let Some(refs) = task.get_mut("refs").and_then(Value::as_array_mut) else {
                continue;
            };
            let mut task_repaired = false;
            let mut max_polluted_ts = 0.0_f64;
            let mut new_max_ref_ts = 0.0_f64;
            for r in refs.iter_mut() {
                let rts = num(&r["ts"]);
                let mut eff = rts;
                if rts > 0.0 {
                    if let Some(sid) = r["sessionId"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        if let Some(ts_map) = msg_ts_cache.get(sid) {
                            let mut actual_ts = 0.0_f64;
                            for key in ["assistantMsgId", "userMsgId"] {
                                if let Some(mid) =
                                    r[key].as_str().map(str::trim).filter(|s| !s.is_empty())
                                {
                                    if let Some(&mts) = ts_map.get(mid) {
                                        actual_ts = actual_ts.max(mts);
                                    }
                                }
                            }
                            if actual_ts > 0.0 && (rts - actual_ts) > REF_TS_POLLUTION_DRIFT_MS {
                                r["ts"] = json!(actual_ts);
                                task_repaired = true;
                                repaired_refs += 1;
                                max_polluted_ts = max_polluted_ts.max(rts);
                                eff = actual_ts;
                            }
                        }
                    }
                }
                new_max_ref_ts = new_max_ref_ts.max(eff);
            }
            if task_repaired {
                repaired_tasks += 1;
                let upd = num(&task["updatedAt"]);
                let floor = new_max_ref_ts.max(num(&task["createdAt"]));
                if floor > 0.0
                    && upd > floor
                    && (upd - max_polluted_ts).abs() <= UPDATED_AT_MATCH_WINDOW_MS
                {
                    task["updatedAt"] = json!(floor);
                }
            }
        }

        if repaired_tasks == 0 {
            return Ok((0, 0));
        }

        match task_native::persist(root, &mut board_val) {
            Ok(()) => return Ok((repaired_tasks, repaired_refs)),
            Err(error) if error == "TASK_BOARD_REVISION_CONFLICT" => continue,
            Err(error) => return Err(error),
        }
    }
    Err("TASK_BOARD_REVISION_CONFLICT".into())
}

/// Start the periodic `scanAndReclassify` background worker in `--no-node` mode:
/// repairs any polluted historical ref timestamps on boot, then waits 6s and
/// ticks every 60s.
pub(crate) fn start_periodic_scan(app: Arc<App>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let root = app.data_root.clone();
        match tokio::task::spawn_blocking(move || repair_polluted_ref_timestamps(&root)).await {
            Ok(Ok((tasks, refs))) if tasks > 0 => {
                eprintln!(
                    "[multicc-gateway] turn_classify: repaired {refs} polluted ref timestamp(s) across {tasks} task(s)"
                );
                let _ = super::air_routes::native::refresh_after_write(&app).await;
            }
            Ok(Ok(_)) => {}
            Ok(Err(error)) => {
                eprintln!("[multicc-gateway] turn_classify: ref timestamp repair skipped: {error}");
            }
            Err(error) => {
                eprintln!(
                    "[multicc-gateway] turn_classify: ref timestamp repair join error: {error}"
                );
            }
        }
        tokio::time::sleep(std::time::Duration::from_secs(SCAN_BOOT_DELAY_SECS)).await;
        let mut interval =
            tokio::time::interval(std::time::Duration::from_secs(SCAN_INTERVAL_SECS));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut cache = ScanCache::default();
        loop {
            interval.tick().await;
            let _ = run_periodic_scan_once(&app, &mut cache).await;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_reply_hint_expires_after_append_replacement_or_error() {
        use std::io::Write;
        let dir = TestDir::new("no-reply");
        let path = dir.path().join("s.json");
        let blank = r#"{"role":"assistant","content":"                    "}"#;
        let text = r#"{"role":"assistant","content":"12345678901234567890"}"#;
        std::fs::write(&path, format!("{blank}\n")).unwrap();
        let (_, hint) = scan_reply(&path, None).unwrap();
        assert!(hint.is_some());
        assert_eq!(scan_reply(&path, hint).unwrap(), (String::new(), hint));
        let mut out = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        writeln!(out, "{text}").unwrap();
        drop(out);
        assert_eq!(
            scan_reply(&path, hint).unwrap(),
            ("12345678901234567890".into(), None)
        );
        std::fs::write(&path, format!("{blank}\n")).unwrap();
        let (_, hint) = scan_reply(&path, None).unwrap();
        let replaced = path.with_extension("new");
        std::fs::write(&replaced, format!("{text}\n")).unwrap();
        std::fs::rename(replaced, &path).unwrap();
        assert!(scan_reply(&path, hint).unwrap().1.is_none());
        std::fs::write(&path, "{}\n{bad}\n{}\n").unwrap();
        assert!(scan_reply(&path, hint).is_err());
    }

    #[test]
    fn unchanged_candidate_list_rechecks_time_windows() {
        let now = 1_700_000_500_000.0;
        let records = scan_candidates(std::iter::once(json!({
            "id":"s", "kind":"chat", "lastActivity":now,
            "taskState":{"classifyUpdatedAt":now}
        })));
        let picked =
            |at| select_scan_candidates(&records, &HashSet::new(), &HashMap::new(), at).len();
        assert_eq!(picked(now), 0);
        assert_eq!(picked(now + SCAN_RETHROTTLE_MS), 1);
        assert_eq!(picked(now + SCAN_MAX_AGE_MS + 1.0), 0);
    }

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
        let cooldowns = HashMap::new();
        let records = scan_candidates(records.into_iter());
        let picked = select_scan_candidates(&records, &inflight, &cooldowns, now);
        let ids: Vec<&str> = picked.iter().map(|c| c.session_id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["need-goal-newest", "need-goal-mid", "need-goal-state"]
        );
        assert_eq!(picked[0].task_id.as_deref(), Some("tsk_b"));
        assert_eq!(picked[2].task_id.as_deref(), Some("tsk_a"));
    }

    #[test]
    fn select_scan_candidates_skips_stale_and_cooling_down_sessions() {
        let now = 1_796_480_000_000.0;
        let sept = now - 65.0 * 86_400_000.0;
        let records = vec![
            // Ancient September session missing goalState must not be scanned
            json!({"id": "old-sept", "kind": "chat", "taskState": {"classifyState": "D", "goal": "老任务", "goalState": null, "lastTurnEndedAt": sept}}),
            // Recent session in failure cooldown must be skipped
            json!({"id": "cooling", "kind": "chat", "taskState": {"classifyState": "D", "goal": "", "endedAt": now - 60_000.0}}),
            // Recent eligible session is picked
            json!({"id": "fresh", "kind": "chat", "taskState": {"classifyState": "D", "goal": "", "endedAt": now - 120_000.0}}),
        ];
        let inflight = HashSet::new();
        let cooldowns = HashMap::from([(
            "cooling".to_owned(),
            ScanCooldownEntry {
                last_attempt_ms: now - 300_000.0, // 5 min ago, failure=1 => 10 min cooldown
                failures: 1,
            },
        )]);
        let records = scan_candidates(records.into_iter());
        let picked = select_scan_candidates(&records, &inflight, &cooldowns, now);
        let ids: Vec<&str> = picked.iter().map(|c| c.session_id.as_str()).collect();
        assert_eq!(ids, vec!["fresh"]);
    }

    struct TestDir(std::path::PathBuf);
    impl TestDir {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "multicc-turn-classify-{label}-{}",
                random_uuid_v4().unwrap()
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn path(&self) -> &std::path::Path {
            &self.0
        }
    }
    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn sync_task_board_after_classify_preserves_historical_timestamps_and_done_status() {
        let dir = TestDir::new("sync");
        let sept_ts = 1_790_614_071_924.0;
        let dec_now = 1_796_481_341_882.0;
        std::fs::write(
            dir.path().join("task_board.json"),
            json!({
                "schemaVersion": 2,
                "revision": 1,
                "tasks": {
                    "tsk_old": {
                        "id": "tsk_old",
                        "title": "历史任务",
                        "status": "done",
                        "createdAt": sept_ts - 60_000.0,
                        "updatedAt": sept_ts,
                        "refs": [{
                            "sessionId": "task-old",
                            "dirId": "d1",
                            "userMsgId": "u1",
                            "assistantMsgId": "a1",
                            "ts": sept_ts,
                            "excerpt": ""
                        }]
                    }
                },
                "modules": {}
            })
            .to_string(),
        )
        .unwrap();

        let res = sync_task_board_after_classify(
            dir.path(),
            "tsk_old",
            "task-old",
            Some("d1"),
            "历史任务摘要",
            Some("项目运维"),
            dec_now,
            Some(sept_ts),
            true,
            None,
            Some("u1"),
            Some("a1"),
        )
        .unwrap()
        .unwrap();
        assert_eq!(res.resolved_id, "tsk_old");

        let board: Value = serde_json::from_str(
            &std::fs::read_to_string(dir.path().join("task_board.json")).unwrap(),
        )
        .unwrap();
        let task = &board["tasks"]["tsk_old"];
        assert_eq!(task["aiTopic"], "项目运维");
        assert_eq!(
            task["status"], "done",
            "background rescan must not reopen done task"
        );
        assert_eq!(
            task["updatedAt"].as_f64().unwrap(),
            sept_ts,
            "background rescan must not bump updatedAt to now"
        );
        assert_eq!(
            task["refs"][0]["ts"].as_f64().unwrap(),
            sept_ts,
            "background rescan must not overwrite ref.ts with now"
        );
        assert_eq!(task["refs"][0]["excerpt"], "历史任务摘要");
    }

    #[test]
    fn repair_polluted_ref_timestamps_restores_polluted_tasks_and_keeps_legitimate_updates() {
        let dir = TestDir::new("repair");
        let history_dir = dir.path().join("chat_history");
        std::fs::create_dir_all(&history_dir).unwrap();

        let sept_ts = 1_790_614_071_924.0;
        let dec_polluted = 1_796_481_341_882.0;
        let dec_legit = 1_796_483_000_000.0;

        std::fs::write(
            history_dir.join("task-old.json"),
            format!(
                "{}\n{}\n",
                json!({"id": "u1", "role": "user", "ts": sept_ts - 10_000.0, "content": "hi"}),
                json!({"id": "a1", "role": "assistant", "ts": sept_ts, "content": "hello"})
            ),
        )
        .unwrap();
        std::fs::write(
            history_dir.join("task-active.json"),
            format!(
                "{}\n{}\n",
                json!({"id": "a_old", "role": "assistant", "ts": sept_ts, "content": "old"}),
                json!({"id": "a_new", "role": "assistant", "ts": dec_legit, "content": "new"})
            ),
        )
        .unwrap();

        std::fs::write(
            dir.path().join("task_board.json"),
            json!({
                "schemaVersion": 2,
                "revision": 3,
                "tasks": {
                    "tsk_polluted": {
                        "id": "tsk_polluted",
                        "title": "被污染的九月任务",
                        "status": "active",
                        "createdAt": sept_ts - 60_000.0,
                        "updatedAt": dec_polluted,
                        "refs": [{
                            "sessionId": "task-old",
                            "userMsgId": "u1",
                            "assistantMsgId": "a1",
                            "ts": dec_polluted,
                            "excerpt": "摘要"
                        }]
                    },
                    "tsk_active": {
                        "id": "tsk_active",
                        "title": "后来又有新消息的任务",
                        "status": "active",
                        "createdAt": sept_ts - 60_000.0,
                        "updatedAt": dec_legit,
                        "refs": [
                            {"sessionId": "task-active", "assistantMsgId": "a_old", "ts": dec_polluted, "excerpt": ""},
                            {"sessionId": "task-active", "assistantMsgId": "a_new", "ts": dec_legit, "excerpt": ""}
                        ]
                    }
                },
                "modules": {}
            })
            .to_string(),
        )
        .unwrap();

        let (tasks, refs) = repair_polluted_ref_timestamps(dir.path()).unwrap();
        assert_eq!((tasks, refs), (2, 2));

        let board: Value = serde_json::from_str(
            &std::fs::read_to_string(dir.path().join("task_board.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            board["tasks"]["tsk_polluted"]["refs"][0]["ts"]
                .as_f64()
                .unwrap(),
            sept_ts
        );
        assert_eq!(
            board["tasks"]["tsk_polluted"]["updatedAt"]
                .as_f64()
                .unwrap(),
            sept_ts
        );
        assert_eq!(
            board["tasks"]["tsk_active"]["refs"][0]["ts"]
                .as_f64()
                .unwrap(),
            sept_ts
        );
        assert_eq!(
            board["tasks"]["tsk_active"]["refs"][1]["ts"]
                .as_f64()
                .unwrap(),
            dec_legit
        );
        assert_eq!(
            board["tasks"]["tsk_active"]["updatedAt"].as_f64().unwrap(),
            dec_legit
        );

        // Second pass must be a no-op (idempotent).
        let (tasks2, refs2) = repair_polluted_ref_timestamps(dir.path()).unwrap();
        assert_eq!((tasks2, refs2), (0, 0));
    }
}

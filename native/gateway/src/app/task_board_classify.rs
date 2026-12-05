//! Best-effort task board module/area/title classification via `app.aux_jobs`.
//!
//! When a task has no assigned module yet (or sits in a provisional `"classify"`
//! module / carries `moduleAssignment`), this module submits a `task_tag` Aux
//! job using `multicc_core::task_board_classification_prompt`, applies the
//! result with `multicc_core::task_domain::classification::classify` (which
//! protects `titleSource == "manual"`), syncs any rewritten title to
//! `task-shells.sqlite` and `session_records`, and refreshes Air.
use std::sync::Arc;

use multicc_core::{
    js::JsString,
    random_id::random_uuid_v4,
    task_board_classification_prompt as prompt,
    task_domain::{board, classification, clean, normalize, num, text, truth},
};
use serde_json::{json, Value};

use super::{now_ms, task_routes::native as task_native, App};
use crate::ws_chat_native::lifecycle;

const BOARD_CLASSIFY_MAX_TOKENS: u64 = 512;
const BOARD_CLASSIFY_MAX_ATTEMPTS: f64 = 2.0;
const BOARD_CLASSIFY_RECENT_TASKS: usize = 30;
const NO_REPLY_PLACEHOLDER: &str = "（尚无助手回复，仅根据用户提交的任务信息归类）";

#[derive(Debug, Clone)]
pub(crate) struct BoardClassifyTrigger {
    pub task_id: String,
    pub session_id: String,
    pub dir_id: Option<String>,
    pub user_text: String,
    pub reply_text: String,
    pub user_msg_id: Option<String>,
    pub assistant_msg_id: Option<String>,
    pub ts: f64,
    pub preserve_activity: bool,
}

/// Spawn a non-blocking best-effort module/title classification job for a task.
pub(crate) fn spawn_classify(app: Arc<App>, trigger: BoardClassifyTrigger) {
    tokio::spawn(async move {
        run_board_classify(app, trigger).await;
    });
}

fn build_board_list(board_val: &Value) -> prompt::BoardList {
    let mut modules = Vec::new();
    if let Some(map) = board_val["modules"].as_object() {
        for module in map.values() {
            if module["source"] == "classify" {
                continue;
            }
            let name = clean(&module["name"], 20);
            if !name.is_empty() && name != "待归类" {
                modules.push(JsString::from_rust_str(&name));
            }
        }
    }

    let mut recent: Vec<(&String, &Value, f64)> = board_val["tasks"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, t)| {
            t.is_object() && t["status"] != "archived" && !truth(&t["moduleAssignment"])
        })
        .map(|(id, t)| (id, t, board::last(t)))
        .collect();
    recent.sort_by(|a, b| b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal));

    let mut tasks = Vec::with_capacity(recent.len().min(BOARD_CLASSIFY_RECENT_TASKS));
    for (id, task, _) in recent.into_iter().take(BOARD_CLASSIFY_RECENT_TASKS) {
        let mod_name = board_val["modules"][text(&task["moduleId"])]["name"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("?");
        let title = text(&task["title"]);
        let areas = task["areas"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .take(3)
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        let line = format!("{id} | {mod_name} | {title} | {areas}");
        tasks.push(JsString::from_rust_str(&line));
    }

    prompt::BoardList { modules, tasks }
}

fn build_targeted_prompt(
    board_val: &Value,
    task_id: &str,
    session_label: &str,
    user_text: &str,
    reply_text: &str,
) -> String {
    let list = build_board_list(board_val);
    let effective_reply = if reply_text.trim().is_empty() {
        NO_REPLY_PLACEHOLDER
    } else {
        reply_text
    };
    let mut rendered = prompt::render(
        list,
        JsString::from_rust_str(if session_label.trim().is_empty() {
            "?"
        } else {
            session_label
        }),
        None,
        prompt::Conversation::Turn {
            user: JsString::from_rust_str(user_text),
            reply: JsString::from_rust_str(effective_reply),
        },
    );
    rendered.push_str("\n\n【本次要求】\n这是用户已确认创建的任务，占位任务 id 为 ");
    rendered.push_str(task_id);
    rendered.push_str("。\n必须输出恰好一个任务并保留 id \"");
    rendered.push_str(task_id);
    rendered.push_str(
        "\"；这里只做模块/标题归类，不合并任务身份。\n必须给出最终 title、module 和 areas，不能返回空 tasks。",
    );
    rendered.to_string_lossy()
}

struct PreparedClassify {
    resolved_task_id: String,
    dir_id: Option<String>,
    user_prompt: String,
    user_text: String,
}

fn prepare_classification(
    root: &std::path::Path,
    trigger: &BoardClassifyTrigger,
    session_label: &str,
    now: f64,
) -> Result<Option<PreparedClassify>, String> {
    for _ in 0..5 {
        let mut board_val = task_native::read_board(root)?;
        if board_val.is_null() {
            return Ok(None);
        }
        let resolved = board::resolve(&board_val, &trigger.task_id);
        if resolved.is_null() {
            return Ok(None);
        }
        let resolved_id = text(&resolved["id"]).to_owned();
        if resolved_id.is_empty() {
            return Ok(None);
        }
        if !classification::task_needs_module_classification(&board_val, &resolved) {
            return Ok(None);
        }
        let prev_attempts = num(&resolved["moduleAssignment"]["attempts"]);
        if prev_attempts >= BOARD_CLASSIFY_MAX_ATTEMPTS {
            return Ok(None);
        }

        let dir_id = trigger.dir_id.clone().or_else(|| {
            let d = board::dir(&board_val, &resolved);
            d.as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        });
        let user_text = if !trigger.user_text.trim().is_empty() {
            trigger.user_text.clone()
        } else {
            text(&resolved["title"]).to_owned()
        };
        if user_text.trim().is_empty() {
            return Ok(None);
        }
        let user_prompt = build_targeted_prompt(
            &board_val,
            &resolved_id,
            session_label,
            &user_text,
            &trigger.reply_text,
        );

        let Some(task) = board_val
            .get_mut("tasks")
            .and_then(Value::as_object_mut)
            .and_then(|tasks| tasks.get_mut(&resolved_id))
            .filter(|task| task.is_object())
        else {
            return Ok(None);
        };
        let mut assignment = task
            .get("moduleAssignment")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        assignment.insert("running".into(), json!(true));
        assignment.insert("attempts".into(), json!(prev_attempts + 1.0));
        assignment.insert("lastAttemptAt".into(), json!(now));
        assignment.insert("lastError".into(), json!(""));
        task["moduleAssignment"] = Value::Object(assignment);
        if num(&task["updatedAt"]) <= 0.0 {
            task["updatedAt"] = json!(if trigger.ts > 0.0 { trigger.ts } else { now });
        }

        match task_native::persist(root, &mut board_val) {
            Ok(()) => {
                return Ok(Some(PreparedClassify {
                    resolved_task_id: resolved_id,
                    dir_id,
                    user_prompt,
                    user_text,
                }));
            }
            Err(error) if error == "TASK_BOARD_REVISION_CONFLICT" => continue,
            Err(error) => return Err(error),
        }
    }
    Err("TASK_BOARD_REVISION_CONFLICT".into())
}

fn record_classification_failure(
    root: &std::path::Path,
    task_id: &str,
    error_code: &str,
) {
    let clean_err = normalize::error(&json!(error_code));
    for _ in 0..5 {
        let Ok(mut board_val) = task_native::read_board(root) else {
            return;
        };
        let Some(task) = board_val
            .get_mut("tasks")
            .and_then(Value::as_object_mut)
            .and_then(|tasks| tasks.get_mut(task_id))
            .filter(|task| task.is_object())
        else {
            return;
        };
        let Some(assignment) = task
            .get_mut("moduleAssignment")
            .and_then(Value::as_object_mut)
        else {
            return;
        };
        assignment.insert("running".into(), json!(false));
        assignment.insert("lastError".into(), clean_err.clone());
        match task_native::persist(root, &mut board_val) {
            Ok(()) => return,
            Err(error) if error == "TASK_BOARD_REVISION_CONFLICT" => continue,
            Err(_) => return,
        }
    }
}

struct AppliedBoardClassify {
    prev_title: Option<String>,
    next_title: String,
    title_changed: bool,
}

fn apply_classification_result(
    root: &std::path::Path,
    task_id: &str,
    entry: &Value,
    ref_obj: &Value,
    message_ts: f64,
    preserve_activity: bool,
    now: f64,
) -> Result<Result<AppliedBoardClassify, String>, String> {
    for _ in 0..5 {
        let mut board_val = task_native::read_board(root)?;
        if board_val.is_null() {
            return Ok(Err("task_not_found".into()));
        }
        let current = board_val["tasks"][task_id].clone();
        if current.is_null() || current["status"] == "archived" || truth(&current["deleting"]) {
            return Ok(Err("task_not_found".into()));
        }
        let prev_title = current["title"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let was_manual = current["titleSource"] == "manual";
        let prev_updated_at = current["updatedAt"].clone();
        let prev_status = current["status"].clone();
        let prev_workflow_stage = current["workflowStage"].clone();
        let existing_max_ref_ts = current["refs"]
            .as_array()
            .map(|refs| refs.iter().map(|r| num(&r["ts"])).fold(0.0_f64, f64::max))
            .unwrap_or(0.0);
        let resolved_ref_ts = if message_ts.is_finite() && message_ts > 0.0 {
            message_ts
        } else if existing_max_ref_ts > 0.0 {
            existing_max_ref_ts
        } else if num(&prev_updated_at) > 0.0 {
            num(&prev_updated_at)
        } else if num(&current["createdAt"]) > 0.0 {
            num(&current["createdAt"])
        } else {
            now
        };
        let mut effective_ref = ref_obj.clone();
        if effective_ref.is_object() {
            effective_ref["ts"] = json!(resolved_ref_ts);
        }

        let nonce = random_uuid_v4().map_err(|err| err.to_string())?;
        let mut cursor = 0usize;
        let input = json!({
            "taskId": task_id,
            "entry": entry,
            "ref": effective_ref,
            "now": now,
            "newIds": [nonce],
            "options": { "allowIdentityMerge": false },
        });
        let applied = classification::classify(&mut board_val, &input, &mut cursor);
        if applied["ok"] != true {
            let code = applied["error"]
                .as_str()
                .unwrap_or("invalid_classification")
                .to_owned();
            return Ok(Err(code));
        }
        if let Some(task_mut) = board_val
            .get_mut("tasks")
            .and_then(Value::as_object_mut)
            .and_then(|tasks| tasks.get_mut(task_id))
            .filter(|task| task.is_object())
        {
            if preserve_activity {
                if num(&prev_updated_at) > 0.0 {
                    task_mut["updatedAt"] = prev_updated_at;
                } else {
                    task_mut["updatedAt"] = json!(resolved_ref_ts);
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
        }
        let next_title = clean(&board_val["tasks"][task_id]["title"], 40);
        let title_changed = !was_manual
            && !next_title.is_empty()
            && prev_title.as_deref() != Some(next_title.as_str());

        match task_native::persist(root, &mut board_val) {
            Ok(()) => {
                return Ok(Ok(AppliedBoardClassify {
                    prev_title,
                    next_title,
                    title_changed,
                }));
            }
            Err(error) if error == "TASK_BOARD_REVISION_CONFLICT" => continue,
            Err(error) => return Err(error),
        }
    }
    Err("TASK_BOARD_REVISION_CONFLICT".into())
}

/// Run one best-effort task board module/area/title classification against `app.aux_jobs`.
pub(crate) async fn run_board_classify(app: Arc<App>, trigger: BoardClassifyTrigger) {
    let Some(aux) = app.aux_jobs.get().cloned() else {
        return;
    };
    if super::aux_transport::status_summary(&app.data_root)["configured"] != true {
        return;
    }
    let task_key = trigger.task_id.trim().to_owned();
    if task_key.is_empty() {
        return;
    }
    {
        let mut inflight = app.inflight_board_classify.lock().await;
        if !inflight.insert(task_key.clone()) {
            return;
        }
    }

    let result = run_board_classify_inner(&app, &aux, &trigger).await;
    if let Err(error) = result {
        eprintln!("[multicc-gateway] task_board_classify ({task_key}): {error}");
    }

    app.inflight_board_classify.lock().await.remove(&task_key);
}

async fn run_board_classify_inner(
    app: &Arc<App>,
    aux: &Arc<super::aux_runtime::Runtime>,
    trigger: &BoardClassifyTrigger,
) -> Result<(), String> {
    let session_label = lifecycle::read_record(app, &trigger.session_id)
        .await
        .ok()
        .and_then(|record| {
            record["label"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| trigger.session_id.clone());

    let root = app.data_root.clone();
    let trigger_for_prep = trigger.clone();
    let label_for_prep = session_label.clone();
    let started_at = now_ms() as f64;
    let Some(prepared) = tokio::task::spawn_blocking(move || {
        prepare_classification(&root, &trigger_for_prep, &label_for_prep, started_at)
    })
    .await
    .map_err(|err| err.to_string())??
    else {
        return Ok(());
    };

    let job_id = random_uuid_v4().map_err(|err| err.to_string())?;
    let job = json!({
        "id": job_id,
        "type": "task_tag",
        "systemPrompt": prompt::system_prompt(false),
        "prompt": prepared.user_prompt,
        "meta": {
            "sessionName": trigger.session_id,
            "sessionId": trigger.session_id,
            "runId": job_id,
            "taskId": prepared.resolved_task_id,
            "source": "task_board_classify",
            "maxTokens": BOARD_CLASSIFY_MAX_TOKENS,
        },
    });

    let answer = aux.submit(&job, false).await;
    let finished_at = now_ms() as f64;
    let raw = match answer {
        Ok(ans) if ans["ok"] == true => ans["result"].as_str().unwrap_or("").to_owned(),
        _ => {
            let root = app.data_root.clone();
            let tid = prepared.resolved_task_id.clone();
            let _ = tokio::task::spawn_blocking(move || {
                record_classification_failure(&root, &tid, "classification_failed");
            })
            .await;
            return Ok(());
        }
    };

    let parsed = classification::parse(&json!(raw), false);
    let entries = parsed["tasks"].as_array().cloned().unwrap_or_default();
    let entry = entries
        .iter()
        .find(|item| item["id"].as_str() == Some(prepared.resolved_task_id.as_str()))
        .or_else(|| entries.first())
        .cloned();
    let Some(entry) = entry else {
        let root = app.data_root.clone();
        let tid = prepared.resolved_task_id.clone();
        let _ = tokio::task::spawn_blocking(move || {
            record_classification_failure(&root, &tid, "empty_classification");
        })
        .await;
        return Ok(());
    };

    let ref_obj = json!({
        "sessionId": trigger.session_id,
        "dirId": prepared.dir_id,
        "userMsgId": trigger.user_msg_id,
        "assistantMsgId": trigger.assistant_msg_id,
        "ts": trigger.ts,
        "excerpt": clean(&json!(prepared.user_text), 140),
    });

    let root = app.data_root.clone();
    let tid = prepared.resolved_task_id.clone();
    let message_ts = trigger.ts;
    let preserve_activity = trigger.preserve_activity;
    let applied = tokio::task::spawn_blocking(move || {
        apply_classification_result(
            &root,
            &tid,
            &entry,
            &ref_obj,
            message_ts,
            preserve_activity,
            finished_at,
        )
    })
    .await
    .map_err(|err| err.to_string())??;

    match applied {
        Ok(outcome) => {
            if outcome.title_changed {
                if let Err(error) = task_native::sync_auto_title(
                    app,
                    &prepared.resolved_task_id,
                    &outcome.next_title,
                    outcome.prev_title.as_deref(),
                    Some(&prepared.user_text),
                )
                .await
                {
                    eprintln!(
                        "[multicc-gateway] task_board_classify title sync ({}): {error}",
                        prepared.resolved_task_id
                    );
                }
            }
            let _ = super::air_routes::native::refresh_after_write(app).await;
        }
        Err(code) => {
            let root = app.data_root.clone();
            let tid = prepared.resolved_task_id.clone();
            let _ = tokio::task::spawn_blocking(move || {
                record_classification_failure(&root, &tid, &code);
            })
            .await;
        }
    }
    Ok(())
}

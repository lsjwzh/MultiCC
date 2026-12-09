//! Best-effort task board module/area/title classification via `app.aux_jobs`.
//!
//! When a task has no assigned module yet (or sits in a provisional `"classify"`
//! module / carries `moduleAssignment`), this module submits a `task_tag` Aux
//! job using `multicc_core::task_board_classification_prompt`, applies the
//! result with `multicc_core::task_domain::classification::classify` (which
//! protects `titleSource == "manual"`), syncs any rewritten title to
//! `task-shells.sqlite` and `session_records`, and refreshes Air.
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use multicc_core::{
    js::JsString,
    random_id::random_uuid_v4,
    search as board_search, search_tokens, task_board_classification_prompt as prompt,
    task_domain::{board, classification, clean, message_search, normalize, num, text, truth},
};
use serde_json::{json, Value};

use super::{now_ms, task_routes::native as task_native, App};
use crate::ws_chat_native::lifecycle;

const BOARD_CLASSIFY_MAX_TOKENS: u64 = 4096;
const BOARD_CLASSIFY_MAX_ATTEMPTS: f64 = 2.0;
const BOARD_CLASSIFY_RECENT_TASKS: usize = 30;
const NO_REPLY_PLACEHOLDER: &str = "（尚无助手回复，仅根据用户提交的任务信息归类）";
const RETRIEVAL_USER_CHARS: usize = 400;
const RETRIEVAL_REPLY_CHARS: usize = 400;
const MESSAGE_HIT_LIMIT: usize = 12;
const RETRIEVAL_BOARD_LIMIT: usize = 5;
const RETRIEVAL_MESSAGE_LIMIT: usize = 3;
const RETRIEVAL_RELATIVE_FLOOR: f64 = 0.35;
const RETRIEVAL_SNIPPET_CHARS: usize = 90;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RelatedTaskCandidate {
    pub task_id: String,
    pub task_name: String,
    pub score: f64,
    pub snippet: String,
}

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

pub(crate) fn attribution_query_text(user_text: &str, reply_text: &str) -> String {
    let user: String = user_text
        .trim()
        .chars()
        .take(RETRIEVAL_USER_CHARS)
        .collect();
    let reply: String = reply_text
        .trim()
        .chars()
        .take(RETRIEVAL_REPLY_CHARS)
        .collect();
    match (user.is_empty(), reply.is_empty()) {
        (true, true) => String::new(),
        (false, true) => user,
        (true, false) => reply,
        (false, false) => format!("{user}\n{reply}"),
    }
}

fn has_strong_query_term(query: &str) -> bool {
    let lower = query.to_lowercase();
    search_tokens::board_query_terms(&lower)
        .iter()
        .any(|(_, weight)| *weight >= 1.0)
}

fn collapse_snippet(raw: &str) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(RETRIEVAL_SNIPPET_CHARS)
        .collect()
}

/// Fail-open historical message FTS lookup for a turn, matching legacy
/// `messageHitsForTurn` in `src/classify/state-machine.js`.
///
/// Excludes `session_id` (self-retrieval is not evidence) and uses
/// `skip_refresh = true` so classification never blocks on a full-corpus rescan.
pub(crate) fn message_hits_for_turn(
    root: &Path,
    board_val: &Value,
    session_id: &str,
    user_text: &str,
    reply_text: &str,
    ref_ids: Option<&[String]>,
) -> Vec<Value> {
    let query = attribution_query_text(user_text, reply_text);
    if query.is_empty() || !has_strong_query_term(&query) {
        return Vec::new();
    }
    if !root.join("search-index.sqlite").exists() {
        return Vec::new();
    }
    let mut request = json!({
        "query": query,
        "limit": MESSAGE_HIT_LIMIT,
        "kinds": ["user", "assistant"],
    });
    let sid = session_id.trim();
    if !sid.is_empty() {
        request["excludeRefIds"] = json!([sid]);
    }
    if let Some(refs) = ref_ids.filter(|ids| !ids.is_empty()) {
        request["refIds"] = json!(refs);
    }
    match message_search::search_with_options(root, board_val, &[], &request, true) {
        Ok(Value::Array(hits)) => hits,
        Ok(_) => Vec::new(),
        Err(err) => {
            eprintln!("[multicc-gateway] message_search_failed ({sid}): {err}");
            Vec::new()
        }
    }
}

fn session_task_map(board_val: &Value) -> HashMap<String, (&str, &Value)> {
    let deleted: HashSet<&str> = board_val["deletedTaskIds"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let mut ranked: Vec<(&str, &Value, f64)> = board_val["tasks"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(id, task)| {
            task.is_object()
                && !deleted.contains(id.as_str())
                && !truth(&task["mergedInto"])
                && !truth(&task["deleting"])
                && task["status"] != "archived"
        })
        .map(|(id, task)| (id.as_str(), task, board::last(task)))
        .collect();
    ranked.sort_by(|a, b| b.2.total_cmp(&a.2).then_with(|| a.0.cmp(b.0)));

    let mut by_session = HashMap::new();
    for (task_id, task, _) in ranked {
        for reference in task["refs"].as_array().into_iter().flatten() {
            if let Some(sid) = reference["sessionId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                by_session.entry(sid.to_owned()).or_insert((task_id, task));
            }
        }
    }
    by_session
}

fn message_related_tasks(
    board_val: &Value,
    hits: &[Value],
    exclusions: &HashSet<String>,
    limit: usize,
) -> Vec<RelatedTaskCandidate> {
    if hits.is_empty() || limit == 0 {
        return Vec::new();
    }
    let by_session = session_task_map(board_val);
    let mut by_task: HashMap<String, RelatedTaskCandidate> = HashMap::new();
    for hit in hits {
        let Some(sid) = hit["sessionId"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let Some(&(task_id, task)) = by_session.get(sid) else {
            continue;
        };
        let score = hit["score"].as_f64().unwrap_or(0.0);
        if !score.is_finite() || score < 0.0 {
            continue;
        }
        if by_task
            .get(task_id)
            .is_some_and(|existing| existing.score >= score)
        {
            continue;
        }
        let snippet_raw = hit["snippet"]["text"]
            .as_str()
            .or_else(|| hit["text"].as_str())
            .unwrap_or("");
        by_task.insert(
            task_id.to_owned(),
            RelatedTaskCandidate {
                task_id: task_id.to_owned(),
                task_name: clean(&task["title"], 60),
                score,
                snippet: collapse_snippet(snippet_raw),
            },
        );
    }
    if by_task.is_empty() {
        return Vec::new();
    }
    // Measure the relative relevance floor before exclusions so dropping the
    // strongest hit cannot lower the bar for weak coincidences. On tiny corpora
    // SQLite FTS5 clamps IDF to ~1e-6 (which rounds to 0.0), so allow score == 0
    // when all matched hits have top == 0.
    let top = by_task
        .values()
        .map(|cand| cand.score)
        .fold(0.0_f64, f64::max);
    let floor = if top > 0.0 {
        top * RETRIEVAL_RELATIVE_FLOOR
    } else {
        0.0
    };
    let mut out: Vec<RelatedTaskCandidate> = by_task
        .into_values()
        .filter(|cand| !exclusions.contains(&cand.task_id) && cand.score >= floor)
        .collect();
    out.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.task_id.cmp(&b.task_id))
    });
    out.truncate(limit);
    out
}

/// Fail-open retrieval of historical tasks related to a turn across both the
/// task board corpus and the full-text message index.
pub(crate) fn related_tasks_for_turn(
    root: &Path,
    board_val: &Value,
    session_id: &str,
    user_text: &str,
    reply_text: &str,
    exclude_task_ids: &[String],
) -> Vec<RelatedTaskCandidate> {
    let query = attribution_query_text(user_text, reply_text);
    if board_val.is_null() || query.is_empty() || !has_strong_query_term(&query) {
        return Vec::new();
    }
    let exclusions: HashSet<String> = exclude_task_ids
        .iter()
        .map(|id| id.trim().to_owned())
        .filter(|id| !id.is_empty())
        .collect();

    let board_hits = board_search::search_board(
        board_val,
        &json!({
            "query": query,
            "limit": (RETRIEVAL_BOARD_LIMIT * 3 + exclusions.len()) as u64,
        }),
    )
    .ok()
    .and_then(|v| v.as_array().cloned())
    .unwrap_or_default();

    let board_top = board_hits
        .first()
        .and_then(|hit| hit["score"].as_f64())
        .filter(|s| s.is_finite() && *s > 0.0)
        .unwrap_or(0.0);
    let mut candidates = Vec::new();
    if board_top > 0.0 {
        let floor = board_top * RETRIEVAL_RELATIVE_FLOOR;
        for hit in &board_hits {
            let task_id = text(&hit["taskId"]).trim();
            if task_id.is_empty() || exclusions.contains(task_id) {
                continue;
            }
            let score = hit["score"].as_f64().unwrap_or(0.0);
            if !score.is_finite() || score < floor {
                continue;
            }
            let snippet_raw = hit["snippet"]["text"].as_str().unwrap_or("");
            candidates.push(RelatedTaskCandidate {
                task_id: task_id.to_owned(),
                task_name: clean(&hit["title"], 60),
                score,
                snippet: collapse_snippet(snippet_raw),
            });
            if candidates.len() >= RETRIEVAL_BOARD_LIMIT {
                break;
            }
        }
    }

    let mut msg_exclusions = exclusions;
    for cand in &candidates {
        msg_exclusions.insert(cand.task_id.clone());
    }
    let msg_hits = message_hits_for_turn(root, board_val, session_id, user_text, reply_text, None);
    let extra = message_related_tasks(
        board_val,
        &msg_hits,
        &msg_exclusions,
        RETRIEVAL_MESSAGE_LIMIT,
    );
    candidates.extend(extra);
    candidates
}

pub(crate) fn format_related_tasks_section(related: &[RelatedTaskCandidate]) -> Option<String> {
    if related.is_empty() {
        return None;
    }
    let lines = related
        .iter()
        .map(|task| {
            let name = if task.task_name.is_empty() {
                "（名称待提取）"
            } else {
                task.task_name.as_str()
            };
            if task.snippet.is_empty() {
                format!("- {}: {name}", task.task_id)
            } else {
                format!("- {}: {name}（{}）", task.task_id, task.snippet)
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    Some(format!(
        "内容相关历史任务（按最新一轮内容从整个任务板和全部历史对话里检索出来的历史任务；括号里是命中的原文片段，只说明内容相关，不证明是同一个任务）：\n{lines}"
    ))
}

fn format_board_task_line(board_val: &Value, id: &str, task: &Value) -> JsString {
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
    JsString::from_rust_str(&format!("{id} | {mod_name} | {title} | {areas}"))
}

fn build_board_list(board_val: &Value, related: &[RelatedTaskCandidate]) -> prompt::BoardList {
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

    let mut tasks =
        Vec::with_capacity(recent.len().min(BOARD_CLASSIFY_RECENT_TASKS) + related.len());
    let mut included = HashSet::new();
    for (id, task, _) in recent.into_iter().take(BOARD_CLASSIFY_RECENT_TASKS) {
        included.insert(id.as_str());
        tasks.push(format_board_task_line(board_val, id, task));
    }
    for cand in related {
        if included.contains(cand.task_id.as_str()) {
            continue;
        }
        let task = &board_val["tasks"][&cand.task_id];
        if task.is_object() && task["status"] != "archived" {
            included.insert(cand.task_id.as_str());
            tasks.push(format_board_task_line(board_val, &cand.task_id, task));
        }
    }

    prompt::BoardList { modules, tasks }
}

fn build_targeted_prompt(
    board_val: &Value,
    task_id: &str,
    session_label: &str,
    user_text: &str,
    reply_text: &str,
    related: &[RelatedTaskCandidate],
) -> String {
    let list = build_board_list(board_val, related);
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
    if let Some(related_section) = format_related_tasks_section(related) {
        rendered.push_str("\n\n");
        rendered.push_str(&related_section);
    }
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
        let exclude_ids = vec![resolved_id.clone()];
        let related = related_tasks_for_turn(
            root,
            &board_val,
            &trigger.session_id,
            &user_text,
            &trigger.reply_text,
            &exclude_ids,
        );
        let user_prompt = build_targeted_prompt(
            &board_val,
            &resolved_id,
            session_label,
            &user_text,
            &trigger.reply_text,
            &related,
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

fn record_classification_failure(root: &std::path::Path, task_id: &str, error_code: &str) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct TempRoot(PathBuf);

    impl TempRoot {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "multicc-board-classify-{label}-{}",
                random_uuid_v4().unwrap()
            ));
            std::fs::create_dir_all(path.join("chat_history")).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn message_hits_for_turn_is_fail_open_when_index_missing() {
        let root = TempRoot::new("missing-idx");
        let hits = message_hits_for_turn(
            root.path(),
            &json!({"tasks": {}}),
            "s-cur",
            "排查支付风控灰度开关",
            "",
            None,
        );
        assert!(hits.is_empty());
        assert!(!root.path().join("search-index.sqlite").exists());
    }

    #[test]
    fn related_tasks_surfaces_historical_task_from_message_fts_and_excludes_self() {
        let root = TempRoot::new("fts-related");
        let history = root.path().join("chat_history");
        std::fs::write(
            history.join("s-old.json"),
            format!(
                "{}\n",
                json!({
                    "id": "m-old",
                    "role": "assistant",
                    "content": "已经完成支付风控灰度开关策略的数据库迁移和回滚脚本",
                    "ts": 1_700_000_001_000_i64
                })
            ),
        )
        .unwrap();
        std::fs::write(
            history.join("s-cur.json"),
            format!(
                "{}\n",
                json!({
                    "id": "m-cur",
                    "role": "user",
                    "content": "继续调整支付风控灰度开关策略的默认阈值",
                    "ts": 1_700_000_100_000_i64
                })
            ),
        )
        .unwrap();

        let sessions = vec![
            json!({"id": "s-old", "dirId": "d1"}),
            json!({"id": "s-cur", "dirId": "d1"}),
        ];
        assert_eq!(message_search::sync_all(root.path(), &sessions).unwrap(), 2);

        // `tsk_old` has a generic title and no matching excerpt, so only
        // full-text message search can surface it.
        let board_val = json!({
            "modules": {"m1": {"id": "m1", "name": "服务端"}},
            "tasks": {
                "tsk_old": {
                    "id": "tsk_old",
                    "title": "历史常规改造",
                    "moduleId": "m1",
                    "status": "active",
                    "updatedAt": 1_700_000_001_000.0,
                    "refs": [{"sessionId": "s-old", "excerpt": "常规改动"}]
                },
                "tsk_cur": {
                    "id": "tsk_cur",
                    "title": "待命名任务",
                    "status": "active",
                    "updatedAt": 1_700_000_100_000.0,
                    "refs": [{"sessionId": "s-cur", "excerpt": ""}]
                }
            }
        });

        let hits = message_hits_for_turn(
            root.path(),
            &board_val,
            "s-cur",
            "继续调整支付风控灰度开关策略的默认阈值",
            "",
            None,
        );
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0]["sessionId"], "s-old");

        let related = related_tasks_for_turn(
            root.path(),
            &board_val,
            "s-cur",
            "继续调整支付风控灰度开关策略的默认阈值",
            "",
            &["tsk_cur".to_owned()],
        );
        assert_eq!(related.len(), 1);
        assert_eq!(related[0].task_id, "tsk_old");
        assert!(related[0].snippet.contains("支付风控灰度开关"));

        let prompt = build_targeted_prompt(
            &board_val,
            "tsk_cur",
            "当前会话",
            "继续调整支付风控灰度开关策略的默认阈值",
            "",
            &related,
        );
        assert!(prompt.contains("内容相关历史任务"));
        assert!(prompt.contains("tsk_old"));
    }
}

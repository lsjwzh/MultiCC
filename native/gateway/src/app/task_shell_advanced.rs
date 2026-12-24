//! Standalone `--no-node` native implementation of the 19 advanced task-shell
//! interactive operations:
//!
//! 1. Task Separation (2):
//!    - `separation-latest`
//!    - `separation-decide`
//! 2. Task Attribution Decisions (5):
//!    - `attribution-list`
//!    - `attribution-accept`
//!    - `attribution-dismiss`
//!    - `attribution-defer`
//!    - `attribution-undo`
//! 3. Task Operations (6):
//!    - `task-operations-list`
//!    - `task-operations-preview`
//!    - `task-operations-apply`
//!    - `task-operations-get`
//!    - `task-operations-cancel`
//!    - `task-operations-undo`
//! 4. Independent Continuations (6):
//!    - `independent-request`
//!    - `independent-list`
//!    - `independent-get`
//!    - `independent-apply`
//!    - `independent-cancel`
//!    - `independent-retry`
//!
//! All durable state lives in `task-shells.sqlite` (`TaskStore` `shell_records`
//! table), `SessionRecords`, `task_board.json`, and `chat_history/`.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;

use multicc_core::chat_history_file;
use multicc_core::js::{self, JsString, JsValue as V};
use multicc_core::session_records::SessionRecords;
use multicc_core::task_domain::{normalize, repository};
use multicc_core::task_store::TaskStore;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::app::App;
use crate::ws_chat_native::lifecycle as owner;

#[path = "task_shell_advanced/attribution.rs"]
mod attribution;
#[path = "task_shell_advanced/continuation.rs"]
mod continuation;
#[path = "task_shell_advanced/operations.rs"]
mod operations;
#[path = "task_shell_advanced/separation.rs"]
mod separation;

use attribution::{attribution_accept, attribution_list, attribution_resolve, attribution_undo};
use continuation::{
    independent_apply, independent_cancel, independent_get, independent_list, independent_request,
    independent_retry,
};
use operations::{
    task_operations_apply, task_operations_cancel, task_operations_get, task_operations_list,
    task_operations_preview, task_operations_undo,
};
use separation::{separation_decide, separation_latest};

const MAX_TURNS_PER_OPERATION: usize = 50;
const MAX_RANGE_TURNS: usize = 500;

pub(super) async fn handle(app: &Arc<App>, payload: Value) -> Result<Value, String> {
    match payload["op"].as_str().unwrap_or_default() {
        "separation-latest" => separation_latest(app, &payload).await,
        "separation-decide" => separation_decide(app, &payload).await,
        "attribution-list" => attribution_list(app, &payload).await,
        "attribution-accept" => attribution_accept(app, &payload).await,
        "attribution-dismiss" => attribution_resolve(app, &payload, false).await,
        "attribution-defer" => attribution_resolve(app, &payload, true).await,
        "attribution-undo" => attribution_undo(app, &payload).await,
        "task-operations-list" => task_operations_list(app, &payload).await,
        "task-operations-preview" => task_operations_preview(app, &payload).await,
        "task-operations-apply" => task_operations_apply(app, &payload).await,
        "task-operations-get" => task_operations_get(app, &payload).await,
        "task-operations-cancel" => task_operations_cancel(app, &payload).await,
        "task-operations-undo" => task_operations_undo(app, &payload).await,
        "independent-request" => independent_request(app, &payload).await,
        "independent-list" => independent_list(app, &payload).await,
        "independent-get" => independent_get(app, &payload).await,
        "independent-apply" => independent_apply(app, &payload).await,
        "independent-cancel" => independent_cancel(app, &payload).await,
        "independent-retry" => independent_retry(app, &payload).await,
        other => Err(rule_err(
            "invalid_task_shell_operation",
            400,
            &format!("Unsupported task-shell operation: {other}"),
            None,
            None,
        )),
    }
}

// ── shared helpers ──────────────────────────────────────────────────────────

fn rule_err(
    code: &str,
    status: u16,
    message: &str,
    conflicts: Option<Value>,
    detail: Option<Value>,
) -> String {
    let mut body = json!({
        "code": code,
        "message": message,
        "status": status,
    });
    if let Some(conflicts) = conflicts {
        body["conflicts"] = conflicts;
    }
    if let Some(detail) = detail {
        body["detail"] = detail;
    }
    format!("TASK_RULE:{body}")
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| error.to_string())?
}

fn open_task_store(root: &Path) -> Result<TaskStore, String> {
    let path = root.join("task-shells.sqlite");
    TaskStore::open(path.to_str().ok_or("invalid task store path")?)
}

fn store_get(tasks: &TaskStore, kind: &str, id: &str) -> Result<Value, String> {
    if id.is_empty() {
        return Ok(Value::Null);
    }
    tasks.delivery_record(kind, id)
}

fn store_list(tasks: &mut TaskStore, kind: &str) -> Result<Vec<Value>, String> {
    let raw = tasks.run(&json!({ "op": "list", "kind": kind }).to_string())?;
    serde_json::from_str::<Vec<Value>>(&raw).map_err(|e| e.to_string())
}

fn store_entries(tasks: &mut TaskStore, kind: &str) -> Result<Vec<(String, Value)>, String> {
    let raw = tasks.run(&json!({ "op": "entries", "kind": kind }).to_string())?;
    let parsed: Vec<Value> = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    let mut out = Vec::with_capacity(parsed.len());
    for pair in parsed {
        if let Some(arr) = pair.as_array() {
            if let (Some(key), Some(val)) = (arr.first().and_then(Value::as_str), arr.get(1)) {
                out.push((key.to_owned(), val.clone()));
            }
        }
    }
    Ok(out)
}

fn store_set(tasks: &mut TaskStore, kind: &str, id: &str, value: &Value) -> Result<(), String> {
    tasks.run(
        &json!({
            "op": "set",
            "kind": kind,
            "id": id,
            "body": value.to_string(),
        })
        .to_string(),
    )?;
    Ok(())
}

fn store_remove(tasks: &mut TaskStore, kind: &str, id: &str) -> Result<(), String> {
    tasks.run(
        &json!({
            "op": "remove",
            "kind": kind,
            "id": id,
        })
        .to_string(),
    )?;
    Ok(())
}

fn with_tx<T>(
    tasks: &mut TaskStore,
    work: impl FnOnce(&mut TaskStore) -> Result<T, String>,
) -> Result<T, String> {
    let frame_raw = tasks.run(&json!({ "op": "begin" }).to_string())?;
    let frame: String = serde_json::from_str(&frame_raw).map_err(|e| e.to_string())?;
    match work(tasks) {
        Ok(value) => {
            if let Err(error) = tasks.run(&json!({ "op": "commit", "frame": frame }).to_string()) {
                let _ = tasks.run(&json!({ "op": "rollback", "frame": frame }).to_string());
                return Err(error);
            }
            Ok(value)
        }
        Err(error) => {
            let _ = tasks.run(&json!({ "op": "rollback", "frame": frame }).to_string());
            Err(error)
        }
    }
}

fn sha256_hex(input: &[u8]) -> String {
    let digest = Sha256::digest(input);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn id_hash(prefix: &str, seed: &Value, len: usize) -> String {
    let hex = sha256_hex(seed.to_string().as_bytes());
    let take = len.min(hex.len());
    format!("{prefix}{}", &hex[..take])
}

fn valid_id(value: &Value) -> Option<String> {
    let raw = value.as_str()?.trim();
    if raw.is_empty() || raw.len() > 200 {
        return None;
    }
    Some(raw.to_owned())
}

fn encode_uri_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        let unreserved = byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            );
        if unreserved {
            out.push(byte as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(&mut out, "%{byte:02X}");
        }
    }
    out
}

fn read_board(root: &Path) -> Value {
    repository::read_board_snapshot(&root.join("task_board.json"))
        .ok()
        .filter(|v| v.is_object())
        .unwrap_or_else(normalize::empty)
}

fn is_board_deleted(board: &Value, task_id: &str) -> bool {
    if task_id.is_empty() {
        return false;
    }
    let in_deleted = board["deletedTaskIds"]
        .as_array()
        .is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(task_id)));
    in_deleted || board["tasks"][task_id]["deleting"] == true
}

fn is_board_archived(board: &Value, task_id: &str) -> bool {
    !task_id.is_empty() && board["tasks"][task_id]["status"].as_str() == Some("archived")
}

fn read_transcript_values(root: &Path, session_id: &str) -> Vec<Value> {
    if owner::check_id(session_id).is_err() {
        return Vec::new();
    }
    let path = chat_history_file::transcript_path(&root.join("chat_history"), session_id);
    chat_history_file::read_transcript(&path)
        .unwrap_or_default()
        .iter()
        .map(js::to_serde)
        .collect()
}

fn task_title(tasks: &TaskStore, task_id: &str) -> Option<String> {
    if task_id.is_empty() {
        return None;
    }
    store_get(tasks, "task", task_id).ok().and_then(|row| {
        row["title"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    })
}

fn git_cmd(cwd: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new(multicc_core::git_binary::git_program())
        .current_dir(cwd)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn sort_key_i64(value: &Value, field: &str) -> i64 {
    value
        .get(field)
        .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|n| n as i64)))
        .unwrap_or(0)
}

// ── Scope & turn helpers for operations / attribution ───────────────────────

struct ShellScope {
    shell_id: String,
    dir_id: String,
    session_ids: Vec<String>,
    revision: String,
}

fn resolve_shell_scope(
    root: &Path,
    records: &SessionRecords,
    tasks: &mut TaskStore,
    shell_id: &str,
) -> Result<ShellScope, String> {
    let shell = store_get(tasks, "shell", shell_id)?;
    if shell.is_null() {
        return Err(rule_err(
            "task_shell_not_found",
            404,
            "Task shell not found",
            None,
            None,
        ));
    }
    let dir_id = shell["dirId"].as_str().unwrap_or_default().to_owned();
    let source = shell["sourceSessionId"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let dir_val = if dir_id.is_empty() {
        None
    } else {
        Some(Value::String(dir_id.clone()))
    };
    let in_dir = |sid: &str| -> bool {
        if sid.is_empty() {
            return false;
        }
        records
            .read(|tables| {
                tables
                    .sessions
                    .get(&JsString::from(sid))
                    .is_some_and(|row| {
                        row.get("taskExecutionSlot") != Some(&V::Bool(true))
                            && (dir_val.is_none()
                                || row.get("dirId").map(js::to_serde).as_ref() == dir_val.as_ref())
                    })
            })
            .unwrap_or(false)
    };
    let mut session_ids = Vec::new();
    let mut seen = HashSet::new();
    if !source.is_empty() && in_dir(&source) && seen.insert(source.clone()) {
        session_ids.push(source.clone());
    }
    let links = store_list(tasks, "link")?;
    let mut linked_tasks = Vec::new();
    for link in links {
        if link["shellId"].as_str() == Some(shell_id) {
            if let Some(tid) = link["taskId"].as_str() {
                linked_tasks.push(tid.to_owned());
                if let Ok(task) = store_get(tasks, "task", tid) {
                    if let Some(sid) = task["sessionId"].as_str() {
                        if in_dir(sid) && seen.insert(sid.to_owned()) {
                            session_ids.push(sid.to_owned());
                        }
                    }
                }
            }
        }
    }
    if session_ids.is_empty() && !source.is_empty() {
        session_ids.push(source);
    }
    if session_ids.is_empty() {
        return Err(rule_err(
            "scope_incomplete",
            409,
            "This conversation is not scoped to a task shell",
            None,
            None,
        ));
    }
    linked_tasks.sort();
    let mut turn_attrs = Vec::new();
    for (key, row) in store_entries(tasks, "turn-attr")? {
        if let Some((sid, _)) = key.split_once(':') {
            if session_ids.iter().any(|s| s == sid) {
                turn_attrs.push(json!([key, row["taskId"], row["updatedAt"]]));
            }
        }
    }
    turn_attrs.sort_by_key(|v| v[0].as_str().unwrap_or_default().to_owned());
    let mut turn_counts = Vec::with_capacity(session_ids.len());
    for sid in &session_ids {
        let history = read_transcript_values(root, sid);
        turn_counts.push(json!([sid, history.len()]));
    }
    let rev_seed = json!({
        "shellId": shell_id,
        "cursorVersion": shell["cursorVersion"],
        "sessions": session_ids,
        "links": linked_tasks,
        "attrs": turn_attrs,
        "counts": turn_counts,
    });
    let revision = sha256_hex(rev_seed.to_string().as_bytes())[..24].to_owned();
    Ok(ShellScope {
        shell_id: shell_id.to_owned(),
        dir_id,
        session_ids,
        revision,
    })
}

async fn detect_busy_turns(app: &App, turns: &[(String, String)]) -> Vec<Value> {
    let mut by_session: HashMap<String, Vec<String>> = HashMap::new();
    for (sid, tid) in turns {
        by_session.entry(sid.clone()).or_default().push(tid.clone());
    }
    let mut busy_set: HashSet<(String, String)> = HashSet::new();
    for (sid, turn_ids) in by_session {
        let live = owner::live(app, &sid).await;
        let is_live = live["streaming"] == true || live["working"] == true;
        let state = owner::task_state(app, &sid).await.ok();
        let pending_turn = state
            .as_ref()
            .and_then(|s| s.get("pendingUserInput"))
            .filter(|p| p.is_object() && p["resolved"] != true)
            .and_then(|p| p["turnId"].as_str().map(str::to_owned));
        let signal_turn = state
            .as_ref()
            .and_then(|s| s["userInputSignalTurnId"].as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let root = app.data_root.clone();
        let sid_clone = sid.clone();
        let active_transcript_turns: HashSet<String> = if is_live {
            blocking(move || {
                let rows = read_transcript_values(&root, &sid_clone);
                let mut active = HashSet::new();
                for row in &rows {
                    if row["streaming"] == true {
                        if let Some(tid) = row["turnId"].as_str().filter(|s| !s.is_empty()) {
                            active.insert(tid.to_owned());
                        }
                    }
                }
                if active.is_empty() {
                    if let Some(last_tid) = rows
                        .iter()
                        .rev()
                        .find_map(|r| r["turnId"].as_str().filter(|s| !s.is_empty()))
                    {
                        active.insert(last_tid.to_owned());
                    }
                }
                Ok(active)
            })
            .await
            .unwrap_or_default()
        } else {
            HashSet::new()
        };

        for tid in turn_ids {
            let pending_match = pending_turn.as_deref() == Some(tid.as_str());
            let live_match = is_live
                && (active_transcript_turns.contains(&tid)
                    || signal_turn.as_deref() == Some(tid.as_str()));
            if pending_match || live_match {
                busy_set.insert((sid.clone(), tid));
            }
        }
    }

    turns
        .iter()
        .filter(|pair| busy_set.contains(*pair))
        .map(|(sid, tid)| {
            json!({
                "sessionId": sid,
                "turnId": tid,
                "reason": "turn_busy",
            })
        })
        .collect()
}

fn turn_order_for_session(root: &Path, session_id: &str) -> Vec<String> {
    let rows = read_transcript_values(root, session_id);
    let mut ordered = Vec::new();
    let mut seen = HashSet::new();
    for row in rows {
        if let Some(tid) = row["turnId"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if seen.insert(tid.to_owned()) {
                ordered.push(tid.to_owned());
            }
        }
    }
    ordered
}

/// Returns `Some(effective_task_id)` if the turn exists in either `turn-attr`
/// overlay or the session transcript (`Some(None)` if the turn exists in the
/// transcript without a stamped `taskId`), or `None` if the turn does not exist.
fn lookup_turn_effective_task(
    tasks: &TaskStore,
    root: &Path,
    session_id: &str,
    turn_id: &str,
) -> Result<Option<Option<String>>, String> {
    let overlay = store_get(tasks, "turn-attr", &format!("{session_id}:{turn_id}"))?;
    if let Some(tid) = overlay["taskId"].as_str().filter(|s| !s.is_empty()) {
        return Ok(Some(Some(tid.to_owned())));
    }
    let rows = read_transcript_values(root, session_id);
    let mut found = false;
    let mut stamped: Option<String> = None;
    for row in rows {
        if row["turnId"].as_str() == Some(turn_id) {
            found = true;
            if let Some(tid) = row["taskId"].as_str().filter(|s| !s.is_empty()) {
                stamped = Some(tid.to_owned());
            }
        }
    }
    if found {
        Ok(Some(stamped))
    } else {
        Ok(None)
    }
}

fn normalized_target_task(target: &Value) -> Result<String, String> {
    let id = target["taskId"].as_str().unwrap_or("").trim();
    if id.is_empty() || id.len() > 200 {
        return Err(rule_err(
            "invalid_target",
            400,
            "a linked target task is required",
            None,
            None,
        ));
    }
    Ok(id.to_owned())
}

fn resolve_turns_input(
    root: &Path,
    scope: &ShellScope,
    input: &Value,
) -> Result<Vec<(String, String)>, String> {
    let range = input.get("range").filter(|v| v.is_object());
    let turns: Vec<(String, String)> = if let Some(range) = range {
        let sid = range["sessionId"].as_str().unwrap_or("").trim();
        let from = range["fromTurnId"].as_str().unwrap_or("").trim();
        let to = range["toTurnId"].as_str().unwrap_or("").trim();
        if sid.is_empty() || from.is_empty() || to.is_empty() {
            return Err(rule_err(
                "invalid_range",
                400,
                "a session and both turn ends are required",
                None,
                None,
            ));
        }
        if !scope.session_ids.iter().any(|s| s == sid) {
            return Err(rule_err(
                "task_not_linked",
                403,
                "Turns outside this conversation cannot be re-attributed",
                Some(json!([{
                    "sessionId": sid,
                    "turnId": to,
                    "reason": "outside_conversation",
                }])),
                None,
            ));
        }
        let ordered = turn_order_for_session(root, sid);
        let start = ordered.iter().position(|t| t == from);
        let end = ordered.iter().position(|t| t == to);
        let (Some(start), Some(end)) = (start, end) else {
            return Err(rule_err(
                "range_not_found",
                409,
                "A selected turn is no longer part of this conversation",
                None,
                None,
            ));
        };
        let (lo, hi) = if start <= end {
            (start, end)
        } else {
            (end, start)
        };
        let slice = &ordered[lo..=hi];
        if slice.len() > MAX_RANGE_TURNS {
            return Err(rule_err(
                "range_too_large",
                409,
                "This range is too long to change in one step",
                None,
                Some(json!({ "turns": slice.len(), "max": MAX_RANGE_TURNS })),
            ));
        }
        slice
            .iter()
            .map(|tid| (sid.to_owned(), tid.clone()))
            .collect()
    } else {
        let Some(raw_turns) = input.get("turns").and_then(Value::as_array) else {
            return Err(rule_err(
                "invalid_turns",
                400,
                "turns must contain 1-50 entries",
                None,
                None,
            ));
        };
        if raw_turns.is_empty() || raw_turns.len() > MAX_TURNS_PER_OPERATION {
            return Err(rule_err(
                "invalid_turns",
                400,
                "turns must contain 1-50 entries",
                None,
                None,
            ));
        }
        let mut seen = HashSet::new();
        let mut parsed = Vec::with_capacity(raw_turns.len());
        for raw in raw_turns {
            let sid = raw["sessionId"].as_str().unwrap_or("").trim();
            let tid = raw["turnId"].as_str().unwrap_or("").trim();
            if sid.is_empty() || tid.is_empty() || sid.len() > 200 || tid.len() > 200 {
                return Err(rule_err(
                    "invalid_turns",
                    400,
                    "invalid turn reference",
                    None,
                    None,
                ));
            }
            let key = format!("{sid}:{tid}");
            if !seen.insert(key) {
                return Err(rule_err(
                    "invalid_turns",
                    400,
                    "duplicate turn reference",
                    None,
                    None,
                ));
            }
            parsed.push((sid.to_owned(), tid.to_owned()));
        }
        parsed
    };

    let outside: Vec<Value> = turns
        .iter()
        .filter(|(sid, _)| !scope.session_ids.iter().any(|s| s == sid))
        .map(|(sid, tid)| {
            json!({
                "sessionId": sid,
                "turnId": tid,
                "reason": "outside_conversation",
            })
        })
        .collect();
    if !outside.is_empty() {
        return Err(rule_err(
            "task_not_linked",
            403,
            "Turns outside this conversation cannot be re-attributed",
            Some(Value::Array(outside)),
            None,
        ));
    }
    Ok(turns)
}

fn turns_to_json(turns: &[(String, String)]) -> Value {
    Value::Array(
        turns
            .iter()
            .map(|(sid, tid)| json!({ "sessionId": sid, "turnId": tid }))
            .collect(),
    )
}

fn preview_token_for(
    shell_id: &str,
    revision: &str,
    turns: &[(String, String)],
    target_task_id: &str,
) -> String {
    let seed = json!({
        "shellId": shell_id,
        "revision": revision,
        "turns": turns_to_json(turns),
        "target": { "taskId": target_task_id },
    });
    sha256_hex(seed.to_string().as_bytes())
}

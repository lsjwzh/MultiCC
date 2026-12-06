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

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use multicc_core::chat_history_file;
use multicc_core::docs_memory_routes::WORKTREE_SUBDIR;
use multicc_core::js::{self, JsString, JsValue as V};
use multicc_core::orchestration_store;
use multicc_core::session_records::{iso_timestamp_now, SessionRecords};
use multicc_core::task_domain::{normalize, repository};
use multicc_core::task_store::TaskStore;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::app::{now_ms, App};
use crate::ws_chat_native::{first_tasks, lifecycle as owner};

const MAX_TURNS_PER_OPERATION: usize = 50;
const MAX_RANGE_TURNS: usize = 500;
const CONTINUATION_TERMINAL: &[&str] = &["applied", "cancelled", "failed"];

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
    let out = Command::new("git")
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

// ── 1. Task Separation (2 ops) ──────────────────────────────────────────────

fn separation_source(
    tasks: &TaskStore,
    session_id: &str,
    receipt_id: &str,
) -> Result<(Value, Value, Value), String> {
    let receipt = store_get(tasks, "receipt", receipt_id)?;
    let source = if receipt.is_object() {
        store_get(tasks, "task", receipt["taskId"].as_str().unwrap_or(""))?
    } else {
        Value::Null
    };
    if !source.is_object() || source["sessionId"].as_str() != Some(session_id) {
        return Err(rule_err(
            "separation_not_found",
            404,
            "Separation suggestion not found",
            None,
            None,
        ));
    }
    let shell = store_get(tasks, "shell", receipt["shellId"].as_str().unwrap_or(""))?;
    Ok((receipt, source, shell))
}

fn separation_usable_shell(
    board: &Value,
    suggestion: &Value,
    source: &Value,
    shell: &Value,
) -> bool {
    let src_id = source["id"].as_str().unwrap_or("");
    if src_id.is_empty() || is_board_deleted(board, src_id) || is_board_archived(board, src_id) {
        return false;
    }
    shell.get("currentTaskId") == Some(&source["id"])
        && shell.get("cursorReceiptId") == Some(&suggestion["receiptId"])
        && shell.get("cursorVersion") == Some(&suggestion["cursorVersion"])
}

fn separation_is_current(
    tasks: &TaskStore,
    root: &Path,
    board: &Value,
    suggestion: &Value,
    anchored: bool,
) -> bool {
    let sid = suggestion["sessionId"].as_str().unwrap_or("");
    let rid = suggestion["receiptId"].as_str().unwrap_or("");
    let Ok((_, source, shell)) = separation_source(tasks, sid, rid) else {
        return false;
    };
    if !separation_usable_shell(board, suggestion, &source, &shell) {
        return false;
    }
    let history = read_transcript_values(root, source["sessionId"].as_str().unwrap_or(""));
    let anchor = suggestion["anchorMessageId"].as_str().unwrap_or("");
    if anchored {
        return history.iter().any(|m| m["id"].as_str() == Some(anchor));
    }
    for m in history.iter().rev() {
        let role = m["role"].as_str().unwrap_or("");
        let has_content = match &m["content"] {
            Value::String(s) => !s.is_empty(),
            Value::Array(a) => !a.is_empty(),
            Value::Null | Value::Bool(false) => false,
            _ => true,
        };
        if matches!(role, "user" | "assistant") && has_content {
            return m["id"].as_str() == Some(anchor);
        }
    }
    false
}

fn separation_split_alive(
    tasks: &TaskStore,
    root: &Path,
    board: &Value,
    suggestion: &Value,
) -> bool {
    let sid = suggestion["sessionId"].as_str().unwrap_or("");
    let rid = suggestion["receiptId"].as_str().unwrap_or("");
    let Ok((_, source, _)) = separation_source(tasks, sid, rid) else {
        return false;
    };
    let src_id = source["id"].as_str().unwrap_or("");
    if src_id.is_empty() || is_board_deleted(board, src_id) || is_board_archived(board, src_id) {
        return false;
    }
    let Some(target_id) = suggestion["taskId"].as_str().filter(|s| !s.is_empty()) else {
        return false;
    };
    let target = store_get(tasks, "task", target_id).unwrap_or(Value::Null);
    if !target.is_object()
        || is_board_deleted(board, target_id)
        || is_board_archived(board, target_id)
    {
        return false;
    }
    let history = read_transcript_values(root, source["sessionId"].as_str().unwrap_or(""));
    let anchor = suggestion["anchorMessageId"].as_str().unwrap_or("");
    history
        .iter()
        .any(|m| m["id"].as_str() == Some(anchor) || m["taskId"].as_str() == Some(target_id))
}

fn separation_public(tasks: &TaskStore, root: &Path, board: &Value, suggestion: &Value) -> Value {
    let has_task_id = suggestion["taskId"].as_str().is_some_and(|s| !s.is_empty());
    let deferred = suggestion
        .get("deferredAt")
        .is_some_and(|v| !v.is_null() && v != &Value::Bool(false) && v != &json!(0));
    let blocked = suggestion["phase"].as_str() == Some("blocked");

    if !has_task_id {
        let valid = separation_is_current(tasks, root, board, suggestion, false);
        if !valid && blocked && separation_is_current(tasks, root, board, suggestion, true) {
            let mut out = suggestion.clone();
            out["deferred"] = json!(true);
            out["stale"] = json!(false);
            return out;
        }
        if !valid {
            if deferred {
                let mut out = suggestion.clone();
                out["deferred"] = json!(true);
                out["stale"] = json!(true);
                return out;
            }
            return Value::Null;
        }
        if deferred {
            let mut out = suggestion.clone();
            out["deferred"] = json!(true);
            out["stale"] = json!(false);
            return out;
        }
        return suggestion.clone();
    }

    let parked = deferred || blocked;
    let alive = separation_split_alive(tasks, root, board, suggestion);
    if !alive && !parked {
        return Value::Null;
    }
    if parked {
        let mut out = suggestion.clone();
        out["deferred"] = json!(true);
        out["stale"] = json!(!alive);
        return out;
    }
    suggestion.clone()
}

async fn separation_latest(app: &Arc<App>, payload: &Value) -> Result<Value, String> {
    let session_id = payload["sessionId"].as_str().unwrap_or("").to_owned();
    let root = app.data_root.clone();
    blocking(move || {
        let mut tasks = open_task_store(&root)?;
        let rows = store_list(&mut tasks, "task-separation")?;
        let Some(latest) = rows
            .into_iter()
            .rfind(|r| r["sessionId"].as_str() == Some(session_id.as_str()))
        else {
            return Ok(Value::Null);
        };
        if latest["state"].as_str() != Some("pending") {
            return Ok(Value::Null);
        }
        let board = read_board(&root);
        Ok(separation_public(&tasks, &root, &board, &latest))
    })
    .await
}

fn select_separation_messages(
    history: &[Value],
    suggestion: &Value,
    receipt: &Value,
) -> Vec<Value> {
    let anchor = suggestion["anchorMessageId"].as_str().unwrap_or("");
    let end = history
        .iter()
        .position(|m| m["id"].as_str() == Some(anchor));
    let candidates = match end {
        Some(idx) => &history[..=idx],
        None => history,
    };
    let turn_id = suggestion["turnId"].as_str().filter(|s| !s.is_empty());
    let receipt_id = receipt["id"].as_str().filter(|s| !s.is_empty());
    let mut selected: Vec<Value> = candidates
        .iter()
        .filter(|m| {
            if let Some(tid) = turn_id {
                m["turnId"].as_str() == Some(tid)
            } else if let Some(rid) = receipt_id {
                m["clientMsgId"].as_str() == Some(rid)
            } else {
                false
            }
        })
        .cloned()
        .collect();
    if selected.is_empty() {
        if let Some(idx) = end {
            if history[idx]["turnId"].as_str().unwrap_or("").is_empty() {
                let mut start = 0usize;
                for (i, m) in candidates.iter().enumerate() {
                    if m["role"].as_str() == Some("user") {
                        start = i;
                    }
                }
                selected = candidates[start..].to_vec();
            }
        }
    }
    if let Some(target_task_id) = suggestion["taskId"].as_str().filter(|s| !s.is_empty()) {
        let mut seen: HashSet<String> = selected
            .iter()
            .filter_map(|m| m["id"].as_str().map(str::to_owned))
            .collect();
        for m in history {
            if m["taskId"].as_str() == Some(target_task_id) {
                let mid = m["id"].as_str().unwrap_or("").to_owned();
                if seen.insert(mid) {
                    selected.push(m.clone());
                }
            }
        }
        let order: HashMap<&str, usize> = history
            .iter()
            .enumerate()
            .filter_map(|(idx, m)| m["id"].as_str().map(|id| (id, idx)))
            .collect();
        selected.sort_by_key(|m| {
            m["id"]
                .as_str()
                .and_then(|id| order.get(id).copied())
                .unwrap_or(usize::MAX)
        });
    }
    selected
        .into_iter()
        .filter(|m| {
            let role = m["role"].as_str().unwrap_or("");
            let has_content = match &m["content"] {
                Value::String(s) => !s.is_empty(),
                Value::Array(a) => !a.is_empty(),
                Value::Null | Value::Bool(false) => false,
                _ => true,
            };
            matches!(role, "user" | "assistant") && has_content && m["displayOnly"] != true
        })
        .collect()
}

async fn separation_decide(app: &Arc<App>, payload: &Value) -> Result<Value, String> {
    let session_id = payload["sessionId"].as_str().unwrap_or("").to_owned();
    let suggestion_id = payload["suggestionId"].as_str().unwrap_or("").to_owned();
    let decision = payload["decision"].as_str().unwrap_or("").to_owned();
    if !matches!(decision.as_str(), "separate" | "keep" | "defer") {
        return Err(rule_err(
            "invalid_input",
            400,
            "decision must be separate, keep or defer",
            None,
            None,
        ));
    }

    let root = app.data_root.clone();
    let sid_check = session_id.clone();
    let sug_check = suggestion_id.clone();
    let dec_check = decision.clone();
    let precheck = blocking(move || {
        let mut tasks = open_task_store(&root)?;
        let suggestion = store_get(&tasks, "task-separation", &sug_check)?;
        if !suggestion.is_object() || suggestion["sessionId"].as_str() != Some(sid_check.as_str()) {
            return Err(rule_err(
                "separation_not_found",
                404,
                "Separation suggestion not found",
                None,
                None,
            ));
        }
        let now = now_ms();
        if dec_check == "defer" {
            let mut next = suggestion.clone();
            if next.get("deferredAt").is_none_or(Value::is_null) {
                next["deferredAt"] = json!(now);
            }
            next["deferCount"] = json!(next["deferCount"].as_i64().unwrap_or(0) + 1);
            store_set(&mut tasks, "task-separation", &sug_check, &next)?;
            return Ok(Some(json!({
                "ok": true,
                "decision": "defer",
                "id": sug_check,
                "deferred": true,
            })));
        }
        let state = suggestion["state"].as_str().unwrap_or("");
        if state == "separated" {
            if dec_check != "separate" {
                return Err(rule_err(
                    "separation_already_resolved",
                    409,
                    "Separation suggestion was already resolved",
                    None,
                    None,
                ));
            }
            return Ok(Some(
                suggestion
                    .get("result")
                    .cloned()
                    .unwrap_or_else(|| json!({ "ok": true, "decision": "separate" })),
            ));
        }
        if state == "kept" {
            if dec_check == "keep" {
                return Ok(Some(json!({ "ok": true, "decision": "keep" })));
            }
            if suggestion["taskId"].as_str().unwrap_or("").is_empty() {
                return Err(rule_err(
                    "separation_already_resolved",
                    409,
                    "Separation suggestion was already resolved",
                    None,
                    None,
                ));
            }
        }
        if dec_check == "keep" {
            if let Some(tid) = suggestion["taskId"].as_str().filter(|s| !s.is_empty()) {
                let task = store_get(&tasks, "task", tid)?;
                if task.is_object() && task["embedded"] != true {
                    return Err(rule_err(
                        "separation_already_confirmed",
                        409,
                        "Separation was already confirmed; retry to finish creating the task",
                        None,
                        None,
                    ));
                }
            }
            let mut next = suggestion.clone();
            next["state"] = json!("kept");
            next["resolvedAt"] = json!(now);
            store_set(&mut tasks, "task-separation", &sug_check, &next)?;
            return Ok(Some(json!({ "ok": true, "decision": "keep" })));
        }
        Ok(None)
    })
    .await?;

    if let Some(answer) = precheck {
        owner::publish(
            app,
            &session_id,
            json!({ "type": "task_separation_updated", "sessionId": session_id }),
        );
        return Ok(answer);
    }

    // decision == "separate": verify source session is not actively streaming/working.
    let live = owner::live(app, &session_id).await;
    if live["streaming"] == true || live["working"] == true {
        return Err(rule_err(
            "task_busy",
            409,
            "The source task is currently busy",
            None,
            None,
        ));
    }

    let source_record = owner::read_record(app, &session_id).await?;
    let root = app.data_root.clone();
    let sid_sep = session_id.clone();
    let sug_sep = suggestion_id.clone();

    let result = owner::write_records(app, move |session_records| {
        let mut tasks = open_task_store(&root)?;
        let suggestion = store_get(&tasks, "task-separation", &sug_sep)?;
        if !suggestion.is_object() || suggestion["sessionId"].as_str() != Some(sid_sep.as_str()) {
            return Err(rule_err(
                "separation_not_found",
                404,
                "Separation suggestion not found",
                None,
                None,
            ));
        }
        let board = read_board(&root);
        let has_task_id = suggestion["taskId"].as_str().is_some_and(|s| !s.is_empty());
        let alive = if has_task_id {
            separation_split_alive(&tasks, &root, &board, &suggestion)
        } else {
            separation_is_current(&tasks, &root, &board, &suggestion, false)
                || (suggestion["phase"].as_str() == Some("blocked")
                    && separation_is_current(&tasks, &root, &board, &suggestion, true))
        };
        if !alive {
            return Err(rule_err(
                "separation_stale",
                409,
                "The conversation has advanced; this suggestion has expired",
                None,
                None,
            ));
        }

        let rid = suggestion["receiptId"].as_str().unwrap_or("");
        let (receipt, src_task, _) = separation_source(&tasks, &sid_sep, rid)?;
        let dir_id = src_task["dirId"].as_str().unwrap_or("").to_owned();
        if dir_id.is_empty() {
            return Err(rule_err(
                "directory_missing",
                404,
                "Source task directory not found",
                None,
                None,
            ));
        }
        let directory = session_records
            .directory(&JsString::from(dir_id.as_str()))?
            .map(|d| js::to_serde(&d))
            .ok_or_else(|| {
                rule_err(
                    "directory_missing",
                    404,
                    "Source task directory not found",
                    None,
                    None,
                )
            })?;
        let dir_path = directory["path"].as_str().unwrap_or("");
        let existing_task = suggestion["taskId"]
            .as_str()
            .filter(|s| !s.is_empty())
            .and_then(|tid| store_get(&tasks, "task", tid).ok())
            .filter(Value::is_object);
        let legacy = existing_task.is_none();
        let target_task_id = match &existing_task {
            Some(t) => t["id"].as_str().unwrap_or("").to_owned(),
            None => id_hash("tsk_", &json!(sug_sep), 32),
        };
        let target_session_id = match &existing_task {
            Some(t) => t["sessionId"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    format!(
                        "task-{}",
                        target_task_id
                            .strip_prefix("tsk_")
                            .unwrap_or(&target_task_id)
                    )
                }),
            None => format!(
                "task-{}",
                target_task_id
                    .strip_prefix("tsk_")
                    .unwrap_or(&target_task_id)
            ),
        };
        let target_shell_id = id_hash("sh_", &json!(target_session_id), 24);
        let now = now_ms();
        let title = suggestion["title"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("新任务")
            .to_owned();
        let src_head = source_record["worktreePath"]
            .as_str()
            .map(Path::new)
            .filter(|p| p.is_dir())
            .and_then(|p| git_cmd(p, &["rev-parse", "--verify", "HEAD"]).ok());

        let worktree_path = Path::new(dir_path)
            .join(WORKTREE_SUBDIR)
            .join(&target_session_id);
        let branch = format!("multicc/{target_session_id}");
        let created_iso = iso_timestamp_now();

        // Ensure target session record exists in SessionRecords.
        let cli = source_record["cli"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("claude")
            .to_owned();
        let mut session_rec = json!({
            "id": target_session_id,
            "dirId": dir_id,
            "kind": "chat",
            "cli": cli,
            "label": title,
            "autoContinue": true,
            "autoCommit": true,
            "taskBoundTaskId": target_task_id,
            "workspaceState": "planned",
            "workspaceBaseCommit": src_head,
            "worktreePath": worktree_path.to_string_lossy(),
            "branch": branch,
            "createdAt": created_iso,
            "lastWorkAt": created_iso,
        });
        for key in [
            "model",
            "effort",
            "provider",
            "providerSelection",
            "agent",
            "rolePrompt",
            "claudeWorkflow",
            "preferSubtasks",
            "subagent",
            "cliAccounts",
        ] {
            if let Some(val) = source_record.get(key).filter(|v| !v.is_null()) {
                session_rec[key] = val.clone();
            }
        }
        let target_key = JsString::from(target_session_id.as_str());
        owner::transact_session(
            session_records,
            "task-shell.separation",
            &target_session_id,
            |tables| {
                if tables.sessions.get(&target_key).is_none() {
                    tables.sessions.insert(js::from_serde(&session_rec))?;
                }
                Ok(())
            },
        )?;

        // Seed matching messages into target transcript and hide them in source.
        let src_history = read_transcript_values(&root, &sid_sep);
        let selected = select_separation_messages(&src_history, &suggestion, &receipt);
        let history_root = root.join("chat_history");
        let target_transcript =
            chat_history_file::transcript_path(&history_root, &target_session_id);
        let mut target_rows: Vec<V> =
            chat_history_file::read_transcript(&target_transcript).unwrap_or_default();
        let mut seeded_messages = 0usize;
        let mut landed_ids: Vec<String> = Vec::new();
        for msg in selected {
            let src_msg_id = msg["id"].as_str().unwrap_or("").to_owned();
            let already = target_rows.iter().any(|row| {
                row.get("sourceSessionId") == Some(&V::from(sid_sep.as_str()))
                    && row.get("sourceMessageId") == Some(&V::from(src_msg_id.as_str()))
            });
            if already {
                if !src_msg_id.is_empty() {
                    landed_ids.push(src_msg_id);
                }
                continue;
            }
            let mut copy = msg.clone();
            copy["taskId"] = json!(target_task_id);
            copy["sourceSessionId"] = json!(sid_sep);
            copy["sourceMessageId"] = json!(src_msg_id);
            if copy.get("contextMessageId").is_none_or(Value::is_null) {
                copy["contextMessageId"] = json!(format!("{sid_sep}:{src_msg_id}"));
            }
            copy["importedBy"] = json!(sug_sep);
            copy["importedAt"] = json!(now);
            target_rows.push(js::from_serde(&copy));
            seeded_messages += 1;
            if !src_msg_id.is_empty() {
                landed_ids.push(src_msg_id);
            }
        }
        if seeded_messages > 0 {
            let (encoded, _) = chat_history_file::encode_rows(&target_rows);
            multicc_core::state_file::write_bytes_atomic(
                &target_transcript,
                &encoded,
                0o600,
                0o700,
            )
            .map_err(|e| e.to_string())?;
            multicc_core::chat_history_index_db::note_mutation();
        }
        if !landed_ids.is_empty() {
            let vis_path = chat_history_file::visibility_path(&history_root, &sid_sep);
            let mut hidden = chat_history_file::read_hidden_ids(&vis_path).unwrap_or_default();
            for mid in &landed_ids {
                hidden.insert(JsString::from(mid.as_str()));
            }
            let _ = chat_history_file::write_hidden_ids(&vis_path, &hidden);
        }

        let url = format!(
            "/air?dir={}&task={}",
            encode_uri_component(&dir_id),
            encode_uri_component(&target_task_id)
        );
        let sep_result = json!({
            "ok": true,
            "decision": "separate",
            "taskId": target_task_id,
            "sessionId": target_session_id,
            "seededMessages": seeded_messages,
            "movedUserInput": null,
            "url": url,
        });

        let baseline = json!({
            "commit": src_head,
            "branch": source_record["branch"],
            "sourceSessionId": sid_sep,
            "sourceWorkspace": source_record["worktreePath"],
        });

        let committed_task = with_tx(&mut tasks, |tx| {
            let task = if legacy {
                let mut runtime = src_task
                    .get("runtime")
                    .filter(|v| v.is_object())
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                for key in [
                    "cli",
                    "model",
                    "provider",
                    "providerSelection",
                    "effort",
                    "claudeWorkflow",
                    "preferSubtasks",
                    "agent",
                    "subagent",
                ] {
                    if let Some(val) = source_record.get(key) {
                        runtime[key] = val.clone();
                    }
                }
                let mut t = json!({
                    "id": target_task_id,
                    "dirId": dir_id,
                    "sessionId": target_session_id,
                    "ownerShellId": target_shell_id,
                    "title": title,
                    "status": "open",
                    "taskFirst": true,
                    "separatedFromTaskId": src_task["id"],
                    "embedded": false,
                    "ready": true,
                    "snapshotIds": [],
                    "forkBaseline": baseline,
                    "createdAt": now,
                    "updatedAt": now,
                    "runtime": runtime,
                });
                if let Some(emp) = src_task.get("assigneeEmployeeId").filter(|v| !v.is_null()) {
                    t["assigneeEmployeeId"] = emp.clone();
                    if let Some(snap) = src_task.get("assigneeSnapshot") {
                        t["assigneeSnapshot"] = snap.clone();
                    }
                }
                store_set(tx, "task", &target_task_id, &t)?;
                t
            } else {
                let mut t = existing_task.clone().unwrap_or_else(|| json!({}));
                let old_shell = t["ownerShellId"].as_str().unwrap_or("").to_owned();
                t["ownerShellId"] = json!(target_shell_id);
                t["sessionId"] = json!(target_session_id);
                t["embedded"] = json!(false);
                t["ready"] = json!(true);
                t["updatedAt"] = json!(now);
                if t.get("forkBaseline").is_none_or(Value::is_null) {
                    t["forkBaseline"] = baseline.clone();
                }
                store_set(tx, "task", &target_task_id, &t)?;
                if !old_shell.is_empty() && old_shell != target_shell_id {
                    let _ = store_remove(tx, "link", &format!("{old_shell}:{target_task_id}"));
                }
                t
            };

            if store_get(tx, "shell", &target_shell_id)?.is_null() {
                store_set(
                    tx,
                    "shell",
                    &target_shell_id,
                    &json!({
                        "id": target_shell_id,
                        "sourceSessionId": target_session_id,
                        "dirId": dir_id,
                        "standalone": true,
                        "currentTaskId": target_task_id,
                        "defaultTaskId": target_task_id,
                        "cursorVersion": 0,
                        "createdAt": task.get("createdAt").cloned().unwrap_or_else(|| json!(now)),
                        "updatedAt": now,
                    }),
                )?;
            }
            store_set(
                tx,
                "link",
                &format!("{target_shell_id}:{target_task_id}"),
                &json!({
                    "shellId": target_shell_id,
                    "taskId": target_task_id,
                }),
            )?;

            let mut updated_sug = suggestion.clone();
            updated_sug["taskId"] = json!(target_task_id);
            updated_sug["state"] = json!("separated");
            updated_sug["phase"] = json!("applied");
            updated_sug["resolvedAt"] = json!(now);
            updated_sug["lastError"] = Value::Null;
            updated_sug["result"] = sep_result.clone();
            store_set(tx, "task-separation", &sug_sep, &updated_sug)?;
            Ok(task)
        })?;

        // Best-effort board index update.
        let board_file = root.join("task_board.json");
        let mut board_doc = read_board(&root);
        let _ = first_tasks::index(&board_file, &mut board_doc, &committed_task);

        Ok(sep_result)
    })
    .await?;

    owner::publish(
        app,
        &session_id,
        json!({ "type": "task_separation_updated", "sessionId": session_id }),
    );
    Ok(result)
}

// ── 2. Task Operations (6 ops) ──────────────────────────────────────────────

fn op_storage_key(shell_id: &str, client_msg_id: &str) -> String {
    id_hash("op_", &json!([shell_id, client_msg_id]), 40)
}

fn public_operation(record: &Value) -> Value {
    if !record.is_object() {
        return Value::Null;
    }
    let mut out = Map::new();
    for key in [
        "id",
        "kind",
        "shellId",
        "status",
        "clientMsgId",
        "targetTaskId",
    ] {
        out.insert(
            key.to_owned(),
            record.get(key).cloned().unwrap_or(Value::Null),
        );
    }
    for key in [
        "previous",
        "turns",
        "effects",
        "appliedAt",
        "queuedAt",
        "resolvedAt",
        "undoneAt",
        "lastError",
    ] {
        out.insert(
            key.to_owned(),
            record.get(key).cloned().unwrap_or(Value::Null),
        );
    }
    out.insert(
        "blocked".to_owned(),
        record
            .get("blocked")
            .filter(|v| v.is_array())
            .cloned()
            .unwrap_or_else(|| json!([])),
    );
    out.insert(
        "createdAt".to_owned(),
        record.get("createdAt").cloned().unwrap_or(Value::Null),
    );
    Value::Object(out)
}

fn find_operation_entry(
    tasks: &mut TaskStore,
    operation_id: &str,
) -> Result<(String, Value), String> {
    if operation_id.is_empty() {
        return Err(rule_err(
            "operation_not_found",
            404,
            "Change not found",
            None,
            None,
        ));
    }
    let direct = store_get(tasks, "task-op", operation_id)?;
    if direct.is_object() && direct["id"].as_str() == Some(operation_id) {
        return Ok((operation_id.to_owned(), direct));
    }
    for (key, row) in store_entries(tasks, "task-op")? {
        if row["id"].as_str() == Some(operation_id) {
            return Ok((key, row));
        }
    }
    Err(rule_err(
        "operation_not_found",
        404,
        "Change not found",
        None,
        None,
    ))
}

async fn task_operations_list(app: &Arc<App>, payload: &Value) -> Result<Value, String> {
    let shell_id = payload["shellId"].as_str().unwrap_or("").to_owned();
    let root = app.data_root.clone();
    blocking(move || {
        let mut tasks = open_task_store(&root)?;
        let rows = store_list(&mut tasks, "task-op")?;
        let filtered: Vec<Value> = rows
            .into_iter()
            .filter(|r| shell_id.is_empty() || r["shellId"].as_str() == Some(shell_id.as_str()))
            .map(|r| public_operation(&r))
            .collect();
        Ok(Value::Array(filtered))
    })
    .await
}

async fn task_operations_preview(app: &Arc<App>, payload: &Value) -> Result<Value, String> {
    let shell_id = payload["shellId"].as_str().unwrap_or("").to_owned();
    let target_task_id = normalized_target_task(&payload["target"])?;
    let root = app.data_root.clone();
    let records = app.session_records()?;
    let input = payload.clone();

    let target_for_blocking = target_task_id.clone();
    let (scope_shell_id, revision, turns, effects, missing_blocked) = blocking(move || {
        let mut tasks = open_task_store(&root)?;
        let scope = resolve_shell_scope(&root, &records, &mut tasks, &shell_id)?;
        let turns = resolve_turns_input(&root, &scope, &input)?;
        let mut effects = Vec::with_capacity(turns.len());
        let mut missing = Vec::new();
        for (sid, tid) in &turns {
            match lookup_turn_effective_task(&tasks, &root, sid, tid)? {
                None => {
                    missing.push(json!({
                        "sessionId": sid,
                        "turnId": tid,
                        "reason": "turn_not_found",
                    }));
                    effects.push(json!({
                        "sessionId": sid,
                        "turnId": tid,
                        "fromTaskId": null,
                        "toTaskId": target_for_blocking,
                        "changed": true,
                    }));
                }
                Some(from) => {
                    let changed = from.as_deref() != Some(target_for_blocking.as_str());
                    effects.push(json!({
                        "sessionId": sid,
                        "turnId": tid,
                        "fromTaskId": from,
                        "toTaskId": target_for_blocking,
                        "changed": changed,
                    }));
                }
            }
        }
        Ok((scope.shell_id, scope.revision, turns, effects, missing))
    })
    .await?;

    let busy_blocked = detect_busy_turns(app, &turns).await;
    let mut blocked = missing_blocked;
    blocked.extend(busy_blocked);

    let changed = effects.iter().filter(|e| e["changed"] == true).count();
    let token = preview_token_for(&scope_shell_id, &revision, &turns, &target_task_id);
    Ok(json!({
        "previewToken": token,
        "shellId": scope_shell_id,
        "scopeRevision": revision,
        "target": { "taskId": target_task_id },
        "effects": effects,
        "blocked": blocked,
        "changed": changed,
        "capabilities": {
            "applicable": blocked.is_empty(),
        },
    }))
}

async fn task_operations_apply(app: &Arc<App>, payload: &Value) -> Result<Value, String> {
    let client_msg_id = valid_id(&payload["clientMsgId"])
        .ok_or_else(|| rule_err("invalid_input", 400, "invalid clientMsgId", None, None))?;
    let shell_id = payload["shellId"].as_str().unwrap_or("").to_owned();
    let target_task_id = normalized_target_task(&payload["target"])?;
    let queue_requested = payload["queue"] == true;
    let expected_revision = payload["expectedRevision"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let preview_token = payload["previewToken"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    // Step 1: resolve scope, turns, and idempotency check.
    let root = app.data_root.clone();
    let records = app.session_records()?;
    let input = payload.clone();
    let sid_for_resolve = shell_id.clone();
    let tid_for_resolve = target_task_id.clone();
    let client_for_resolve = client_msg_id.clone();

    enum PreApply {
        Done(Value),
        Proceed {
            key: String,
            fingerprint: String,
            turns: Vec<(String, String)>,
        },
    }

    let pre = blocking(move || {
        let mut tasks = open_task_store(&root)?;
        let scope = resolve_shell_scope(&root, &records, &mut tasks, &sid_for_resolve)?;
        let turns = resolve_turns_input(&root, &scope, &input)?;
        let key = op_storage_key(&scope.shell_id, &client_for_resolve);
        let fp_seed = json!({
            "turns": turns_to_json(&turns),
            "target": { "taskId": tid_for_resolve },
        });
        let fingerprint = sha256_hex(fp_seed.to_string().as_bytes());
        let existing = store_get(&tasks, "task-op", &key)?;
        if existing.is_object() {
            if existing["fingerprint"].as_str() != Some(fingerprint.as_str()) {
                return Err(rule_err(
                    "idempotency_conflict",
                    409,
                    "This operation id was used for a different change",
                    None,
                    None,
                ));
            }
            if matches!(existing["status"].as_str(), Some("applied" | "reverted")) {
                return Ok(PreApply::Done(public_operation(&existing)));
            }
        }
        Ok(PreApply::Proceed {
            key,
            fingerprint,
            turns,
        })
    })
    .await?;

    let (key, fingerprint, turns) = match pre {
        PreApply::Done(result) => return Ok(result),
        PreApply::Proceed {
            key,
            fingerprint,
            turns,
        } => (key, fingerprint, turns),
    };

    // Step 2: check live busy turns outside spawn_blocking.
    let busy_blocked = detect_busy_turns(app, &turns).await;

    // Step 3: validate revision, previewToken, target task, and commit.
    let root = app.data_root.clone();
    let records = app.session_records()?;
    let turns_clone = turns.clone();
    let target_clone = target_task_id.clone();
    let shell_clone = shell_id.clone();

    let (public_op, affected_sessions, was_applied) = blocking(move || {
        let mut tasks = open_task_store(&root)?;
        let scope = resolve_shell_scope(&root, &records, &mut tasks, &shell_clone)?;
        if let Some(expected) = expected_revision.as_deref() {
            if expected != scope.revision {
                return Err(rule_err(
                    "scope_revision_conflict",
                    409,
                    "The conversation changed since this change was previewed",
                    None,
                    None,
                ));
            }
        }
        let existing = store_get(&tasks, "task-op", &key)?;
        let now = now_ms();
        if !busy_blocked.is_empty() {
            if queue_requested {
                if existing["status"].as_str() == Some("queued") {
                    return Ok((public_operation(&existing), Vec::new(), false));
                }
                let row = json!({
                    "id": existing["id"].as_str().unwrap_or(&key),
                    "shellId": scope.shell_id,
                    "kind": "assign",
                    "status": "queued",
                    "clientMsgId": client_msg_id,
                    "fingerprint": fingerprint,
                    "targetTaskId": target_clone,
                    "turns": turns_to_json(&turns_clone),
                    "blocked": busy_blocked,
                    "createdAt": existing.get("createdAt").filter(|v| !v.is_null()).cloned().unwrap_or_else(|| json!(now)),
                    "queuedAt": now,
                });
                store_set(&mut tasks, "task-op", &key, &row)?;
                return Ok((public_operation(&row), Vec::new(), false));
            }
            return Err(rule_err(
                "turn_busy",
                409,
                "Wait for the running turn to finish before changing its attribution",
                None,
                None,
            ));
        }

        // Verify all turns exist and collect effects/previous.
        let mut effects = Vec::with_capacity(turns_clone.len());
        let mut previous = Vec::with_capacity(turns_clone.len());
        for (sid, tid) in &turns_clone {
            let Some(from) = lookup_turn_effective_task(&tasks, &root, sid, tid)? else {
                return Err(rule_err(
                    "turn_not_found",
                    404,
                    "A referenced turn does not exist in this conversation",
                    None,
                    None,
                ));
            };
            let from_title = from
                .as_deref()
                .and_then(|fid| task_title(&tasks, fid));
            let changed = from.as_deref() != Some(target_clone.as_str());
            effects.push(json!({
                "sessionId": sid,
                "turnId": tid,
                "fromTaskId": from,
                "toTaskId": target_clone,
                "changed": changed,
            }));
            previous.push(json!({
                "sessionId": sid,
                "turnId": tid,
                "taskId": from,
                "taskName": from_title,
            }));
        }

        if let Some(token) = preview_token.as_deref() {
            let current_token =
                preview_token_for(&scope.shell_id, &scope.revision, &turns_clone, &target_clone);
            if token != current_token {
                return Err(rule_err(
                    "preview_stale",
                    409,
                    "The preview is no longer current; preview again",
                    None,
                    None,
                ));
            }
        }

        // Verify target task exists and belongs to the same project.
        let target_task = store_get(&tasks, "task", &target_clone)?;
        if !target_task.is_object() {
            return Err(rule_err(
                "task_not_found",
                404,
                "Target task not found",
                None,
                None,
            ));
        }
        let target_dir = target_task["dirId"].as_str().unwrap_or("");
        if !scope.dir_id.is_empty() && !target_dir.is_empty() && target_dir != scope.dir_id {
            return Err(rule_err(
                "project_mismatch",
                403,
                "Target task belongs to a different project",
                None,
                None,
            ));
        }
        let target_title = target_task["title"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let record = json!({
            "id": key,
            "shellId": scope.shell_id,
            "kind": "assign",
            "status": "applied",
            "clientMsgId": client_msg_id,
            "fingerprint": fingerprint,
            "targetTaskId": target_clone,
            "previous": previous,
            "effects": effects,
            "createdAt": existing.get("createdAt").filter(|v| !v.is_null()).cloned().unwrap_or_else(|| json!(now)),
            "queuedAt": existing.get("queuedAt").cloned().unwrap_or(Value::Null),
            "appliedAt": now,
        });

        with_tx(&mut tasks, |tx| {
            if existing["status"].as_str() == Some("queued") {
                let current = store_get(tx, "task-op", &key)?;
                if current["status"].as_str() != Some("queued") {
                    return Err(rule_err(
                        "operation_cancelled",
                        409,
                        "This queued change was withdrawn",
                        None,
                        None,
                    ));
                }
            }
            // Ensure target task is linked to this shell.
            let link_key = format!("{}:{}", scope.shell_id, target_clone);
            if store_get(tx, "link", &link_key)?.is_null() {
                store_set(
                    tx,
                    "link",
                    &link_key,
                    &json!({ "shellId": scope.shell_id, "taskId": target_clone }),
                )?;
            }
            for (sid, tid) in &turns_clone {
                store_set(
                    tx,
                    "turn-attr",
                    &format!("{sid}:{tid}"),
                    &json!({
                        "sessionId": sid,
                        "turnId": tid,
                        "taskId": target_clone,
                        "taskName": target_title,
                        "operationId": key,
                        "updatedAt": now,
                    }),
                )?;
            }
            store_set(tx, "task-op", &key, &record)?;
            Ok(())
        })?;

        let mut affected: Vec<String> = turns_clone
            .iter()
            .map(|(sid, _)| sid.clone())
            .collect();
        affected.sort();
        affected.dedup();
        Ok((public_operation(&record), affected, true))
    })
    .await?;

    if was_applied {
        let op_id = public_op["id"].as_str().unwrap_or("").to_owned();
        for sid in affected_sessions {
            owner::publish(
                app,
                &sid,
                json!({
                    "type": "task_attribution_updated",
                    "operationId": op_id,
                    "kind": "applied",
                }),
            );
        }
    }
    Ok(public_op)
}

async fn task_operations_get(app: &Arc<App>, payload: &Value) -> Result<Value, String> {
    let operation_id = payload["operationId"].as_str().unwrap_or("").to_owned();
    let root = app.data_root.clone();
    blocking(move || {
        let mut tasks = open_task_store(&root)?;
        let (_, row) = find_operation_entry(&mut tasks, &operation_id)?;
        Ok(public_operation(&row))
    })
    .await
}

async fn task_operations_cancel(app: &Arc<App>, payload: &Value) -> Result<Value, String> {
    let operation_id = payload["operationId"].as_str().unwrap_or("").to_owned();
    let cancel_client_id = payload
        .get("clientMsgId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let root = app.data_root.clone();
    blocking(move || {
        let mut tasks = open_task_store(&root)?;
        let (key, row) = find_operation_entry(&mut tasks, &operation_id)?;
        if row["status"].as_str() == Some("cancelled") {
            return Ok(public_operation(&row));
        }
        if row["status"].as_str() != Some("queued") {
            return Err(rule_err(
                "operation_not_queued",
                409,
                "Only queued operations can be cancelled",
                None,
                None,
            ));
        }
        let mut next = row.clone();
        next["status"] = json!("cancelled");
        next["resolvedAt"] = json!(now_ms());
        next["cancelClientMsgId"] = cancel_client_id.map(Value::String).unwrap_or(Value::Null);
        store_set(&mut tasks, "task-op", &key, &next)?;
        Ok(public_operation(&next))
    })
    .await
}

async fn task_operations_undo(app: &Arc<App>, payload: &Value) -> Result<Value, String> {
    let operation_id = payload["operationId"].as_str().unwrap_or("").to_owned();
    let undo_client_id = match payload.get("clientMsgId") {
        None | Some(Value::Null) => format!("undo_{operation_id}"),
        Some(value) => valid_id(value)
            .ok_or_else(|| rule_err("invalid_input", 400, "invalid clientMsgId", None, None))?,
    };
    let root = app.data_root.clone();
    let (public_op, affected_sessions) = blocking(move || {
        let mut tasks = open_task_store(&root)?;
        let (key, record) = find_operation_entry(&mut tasks, &operation_id)?;
        if record["status"].as_str() != Some("applied") {
            return Err(rule_err(
                "operation_not_applied",
                409,
                "This change is not applied",
                None,
                None,
            ));
        }
        let previous = record["previous"].as_array().cloned().unwrap_or_default();
        let rec_id = record["id"].as_str().unwrap_or(&key).to_owned();
        let mut conflicts = Vec::new();
        for item in &previous {
            let sid = item["sessionId"].as_str().unwrap_or("");
            let tid = item["turnId"].as_str().unwrap_or("");
            let current = store_get(&tasks, "turn-attr", &format!("{sid}:{tid}"))?;
            if current["operationId"].as_str() == Some(rec_id.as_str()) {
                continue;
            }
            if item["taskId"].is_null() && current.is_null() {
                continue;
            }
            conflicts.push(json!({
                "sessionId": sid,
                "turnId": tid,
                "reason": "changed_after_operation",
            }));
        }
        if !conflicts.is_empty() {
            return Err(rule_err(
                "undo_conflict",
                409,
                "These turns changed after this operation",
                Some(Value::Array(conflicts)),
                None,
            ));
        }

        let now = now_ms();
        let mut affected = Vec::new();
        let updated = with_tx(&mut tasks, |tx| {
            for item in &previous {
                let sid = item["sessionId"].as_str().unwrap_or("");
                let tid = item["turnId"].as_str().unwrap_or("");
                if !sid.is_empty() {
                    affected.push(sid.to_owned());
                }
                let attr_key = format!("{sid}:{tid}");
                if let Some(prev_task_id) = item["taskId"].as_str().filter(|s| !s.is_empty()) {
                    let prev_name = item["taskName"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .or_else(|| task_title(tx, prev_task_id));
                    store_set(
                        tx,
                        "turn-attr",
                        &attr_key,
                        &json!({
                            "sessionId": sid,
                            "turnId": tid,
                            "taskId": prev_task_id,
                            "taskName": prev_name,
                            "operationId": format!("undo:{rec_id}"),
                            "updatedAt": now,
                        }),
                    )?;
                } else {
                    let cur = store_get(tx, "turn-attr", &attr_key)?;
                    if cur["operationId"].as_str() == Some(rec_id.as_str()) {
                        store_remove(tx, "turn-attr", &attr_key)?;
                    }
                }
            }
            let mut next = record.clone();
            next["status"] = json!("reverted");
            next["undoneAt"] = json!(now);
            next["undoClientMsgId"] = json!(undo_client_id);
            store_set(tx, "task-op", &key, &next)?;
            Ok(next)
        })?;
        affected.sort();
        affected.dedup();
        Ok((public_operation(&updated), affected))
    })
    .await?;

    let op_id = public_op["id"].as_str().unwrap_or("").to_owned();
    for sid in affected_sessions {
        owner::publish(
            app,
            &sid,
            json!({
                "type": "task_attribution_updated",
                "operationId": op_id,
                "kind": "reverted",
            }),
        );
    }
    Ok(public_op)
}

// ── 3. Task Attribution Decisions (5 ops) ───────────────────────────────────

fn is_decision_open(state: &str) -> bool {
    matches!(state, "pending" | "unclassified" | "deferred" | "queued")
}

fn public_decision(tasks: &TaskStore, row: &Value) -> Value {
    if !row.is_object() {
        return Value::Null;
    }
    let mut out = Map::new();
    for key in [
        "id",
        "shellId",
        "sessionId",
        "turnId",
        "receiptId",
        "fromTaskId",
        "toTaskId",
        "relation",
        "mode",
        "action",
        "path",
        "state",
        "reason",
        "createdAt",
    ] {
        out.insert(key.to_owned(), row.get(key).cloned().unwrap_or(Value::Null));
    }
    let from_title = row["fromTaskId"]
        .as_str()
        .and_then(|id| task_title(tasks, id));
    let to_title = row["toTaskId"]
        .as_str()
        .and_then(|id| task_title(tasks, id))
        .or_else(|| {
            row["taskName"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        });
    out.insert(
        "fromTaskTitle".to_owned(),
        from_title.map(Value::String).unwrap_or(Value::Null),
    );
    out.insert(
        "toTaskTitle".to_owned(),
        to_title.map(Value::String).unwrap_or(Value::Null),
    );
    out.insert("hidden".to_owned(), json!(row["hidden"] == true));
    for key in [
        "taskName",
        "directoryHint",
        "updatedAt",
        "resolvedAt",
        "deferredAt",
        "queuedAt",
        "apply",
        "lastError",
    ] {
        out.insert(key.to_owned(), row.get(key).cloned().unwrap_or(Value::Null));
    }
    out.insert(
        "revisions".to_owned(),
        json!(row["revisions"].as_i64().unwrap_or(0)),
    );
    out.insert(
        "queueAttempts".to_owned(),
        json!(row["queueAttempts"].as_i64().unwrap_or(0)),
    );
    Value::Object(out)
}

fn lookup_decision(tasks: &TaskStore, shell_id: &str, decision_id: &str) -> Result<Value, String> {
    let row = store_get(tasks, "attr-decision", decision_id)?;
    if !row.is_object() || row["shellId"].as_str() != Some(shell_id) {
        return Err(rule_err(
            "attribution_decision_not_found",
            404,
            "Suggestion not found",
            None,
            None,
        ));
    }
    Ok(row)
}

fn publish_attribution_notice(app: &App, row: &Value, kind: &str, include_hint: bool) {
    let Some(sid) = row["sessionId"].as_str().filter(|s| !s.is_empty()) else {
        return;
    };
    let mut notice = json!({
        "type": "task_attribution_updated",
        "decisionId": row["id"],
        "state": row["state"],
        "kind": kind,
    });
    if include_hint && row.get("directoryHint").is_some_and(Value::is_object) {
        notice["directoryHint"] = row["directoryHint"].clone();
    }
    if kind == "applied" {
        notice["toTaskId"] = row["toTaskId"].clone();
        notice["fromTaskId"] = row["fromTaskId"].clone();
    }
    owner::publish(app, sid, notice);
}

async fn attribution_list(app: &Arc<App>, payload: &Value) -> Result<Value, String> {
    let shell_id = payload["shellId"].as_str().unwrap_or("").to_owned();
    let include_hidden = payload["includeHidden"] == true;
    let root = app.data_root.clone();
    blocking(move || {
        let mut tasks = open_task_store(&root)?;
        let mut rows: Vec<Value> = store_list(&mut tasks, "attr-decision")?
            .into_iter()
            .filter(|r| {
                r["shellId"].as_str() == Some(shell_id.as_str())
                    && (include_hidden || r["hidden"] != true)
            })
            .collect();
        rows.sort_by_key(|r| Reverse(sort_key_i64(r, "createdAt")));
        let out: Vec<Value> = rows.iter().map(|r| public_decision(&tasks, r)).collect();
        Ok(Value::Array(out))
    })
    .await
}

async fn attribution_accept(app: &Arc<App>, payload: &Value) -> Result<Value, String> {
    let shell_id = payload["shellId"].as_str().unwrap_or("").to_owned();
    let decision_id = payload["decisionId"].as_str().unwrap_or("").to_owned();
    let client_msg_id = match payload.get("clientMsgId") {
        None | Some(Value::Null) => format!("accept_{decision_id}"),
        Some(value) => valid_id(value)
            .ok_or_else(|| rule_err("invalid_input", 400, "invalid clientMsgId", None, None))?,
    };

    let root = app.data_root.clone();
    let sh = shell_id.clone();
    let dec = decision_id.clone();
    let (already_done, row) = blocking(move || {
        let tasks = open_task_store(&root)?;
        let row = lookup_decision(&tasks, &sh, &dec)?;
        if row["state"].as_str() == Some("applied") {
            return Ok((Some(public_decision(&tasks, &row)), row));
        }
        let state = row["state"].as_str().unwrap_or("");
        if !is_decision_open(state) {
            return Err(rule_err(
                "attribution_decision_resolved",
                409,
                "This suggestion is already resolved",
                None,
                None,
            ));
        }
        let to_task_id = row["toTaskId"].as_str().unwrap_or("");
        if row["path"].as_str() == Some("none") || to_task_id.is_empty() {
            return Err(rule_err(
                "attribution_verdict_unavailable",
                409,
                "This verdict has no target; classify the turn again",
                None,
                None,
            ));
        }
        let shell = store_get(&tasks, "shell", &sh)?;
        let target = store_get(&tasks, "task", to_task_id)?;
        if let (Some(target_dir), Some(shell_dir)) = (
            target["dirId"].as_str().filter(|s| !s.is_empty()),
            shell["dirId"].as_str().filter(|s| !s.is_empty()),
        ) {
            if target_dir != shell_dir {
                return Err(rule_err(
                    "project_mismatch",
                    403,
                    "Target task belongs to a different project",
                    None,
                    None,
                ));
            }
        }
        Ok((None, row))
    })
    .await?;

    if let Some(done) = already_done {
        return Ok(done);
    }

    // Check if the referenced turn is currently busy; if so, mark decision queued.
    let turn_sid = row["sessionId"].as_str().unwrap_or("").to_owned();
    let turn_tid = row["turnId"].as_str().unwrap_or("").to_owned();
    if !turn_sid.is_empty() && !turn_tid.is_empty() {
        let busy = detect_busy_turns(app, &[(turn_sid.clone(), turn_tid.clone())]).await;
        if !busy.is_empty() {
            let root = app.data_root.clone();
            let row_q = row.clone();
            let client_q = client_msg_id.clone();
            let (updated_row, public_row) = blocking(move || {
                let mut tasks = open_task_store(&root)?;
                let now = now_ms();
                let mut next = row_q;
                next["state"] = json!("queued");
                if next.get("queuedAt").is_none_or(Value::is_null) {
                    next["queuedAt"] = json!(now);
                }
                next["updatedAt"] = json!(now);
                next["queueAttempts"] = json!(next["queueAttempts"].as_i64().unwrap_or(0));
                if next.get("queueClientMsgId").is_none_or(Value::is_null) {
                    next["queueClientMsgId"] = json!(client_q);
                }
                store_set(&mut tasks, "attr-decision", &decision_id, &next)?;
                let pub_row = public_decision(&tasks, &next);
                Ok((next, pub_row))
            })
            .await?;
            publish_attribution_notice(app, &updated_row, "queued", false);
            return Ok(public_row);
        }
    }

    let is_identity = row["path"].as_str() == Some("identity");
    if is_identity {
        let root = app.data_root.clone();
        let row_id_move = row.clone();
        let sh_id = shell_id.clone();
        let client_id = client_msg_id.clone();
        let (updated_row, public_row) = blocking(move || {
            let mut tasks = open_task_store(&root)?;
            let now = now_ms();
            let to_task_id = row_id_move["toTaskId"].as_str().unwrap_or("").to_owned();
            let receipt_id = row_id_move["receiptId"].as_str().unwrap_or("").to_owned();
            let session_id = row_id_move["sessionId"].as_str().unwrap_or("").to_owned();
            let shell = store_get(&tasks, "shell", &sh_id)?;
            if !shell.is_object() {
                return Err(rule_err(
                    "task_shell_not_found",
                    404,
                    "Task shell not found",
                    None,
                    None,
                ));
            }
            let next_row = with_tx(&mut tasks, |tx| {
                // Ensure target task exists; create lightweight task entry if absent.
                if store_get(tx, "task", &to_task_id)?.is_null() {
                    let title = row_id_move["taskName"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .unwrap_or("新任务");
                    store_set(
                        tx,
                        "task",
                        &to_task_id,
                        &json!({
                            "id": to_task_id,
                            "dirId": shell["dirId"],
                            "sessionId": session_id,
                            "ownerShellId": sh_id,
                            "title": title,
                            "status": "open",
                            "ready": true,
                            "createdAt": now,
                            "updatedAt": now,
                        }),
                    )?;
                }
                let link_key = format!("{sh_id}:{to_task_id}");
                if store_get(tx, "link", &link_key)?.is_null() {
                    store_set(
                        tx,
                        "link",
                        &link_key,
                        &json!({ "shellId": sh_id, "taskId": to_task_id }),
                    )?;
                }
                let mut next_shell = shell.clone();
                next_shell["currentTaskId"] = json!(to_task_id);
                next_shell["cursorVersion"] =
                    json!(next_shell["cursorVersion"].as_i64().unwrap_or(0) + 1);
                next_shell["updatedAt"] = json!(now);
                store_set(tx, "shell", &sh_id, &next_shell)?;
                if !receipt_id.is_empty() {
                    let mut rec = store_get(tx, "receipt", &receipt_id)?;
                    if rec.is_object() {
                        rec["taskId"] = json!(to_task_id);
                        store_set(tx, "receipt", &receipt_id, &rec)?;
                    }
                }
                let mut next = row_id_move.clone();
                next["state"] = json!("applied");
                next["resolvedAt"] = json!(now);
                next["apply"] = json!({
                    "kind": "identity",
                    "taskId": to_task_id,
                    "clientMsgId": client_id,
                });
                store_set(tx, "attr-decision", &decision_id, &next)?;
                Ok(next)
            })?;
            let pub_row = public_decision(&tasks, &next_row);
            Ok((next_row, pub_row))
        })
        .await?;
        publish_attribution_notice(app, &updated_row, "applied", true);
        return Ok(public_row);
    }

    // Overlay path: delegate to task_operations_apply for this single turn.
    let op_payload = json!({
        "op": "task-operations-apply",
        "shellId": shell_id,
        "clientMsgId": client_msg_id,
        "queue": false,
        "turns": [{
            "sessionId": row["sessionId"],
            "turnId": row["turnId"],
        }],
        "target": {
            "taskId": row["toTaskId"],
        },
    });
    match task_operations_apply(app, &op_payload).await {
        Ok(op_result) => {
            let root = app.data_root.clone();
            let row_done = row.clone();
            let client_done = client_msg_id.clone();
            let (updated_row, public_row) = blocking(move || {
                let mut tasks = open_task_store(&root)?;
                let now = now_ms();
                let mut next = row_done;
                let applied = op_result["status"].as_str() == Some("applied");
                next["state"] = json!(if applied { "applied" } else { "reverted" });
                next["resolvedAt"] = json!(now);
                next["apply"] = json!({
                    "kind": "overlay",
                    "operationId": op_result["id"],
                    "clientMsgId": client_done,
                });
                store_set(&mut tasks, "attr-decision", &decision_id, &next)?;
                let pub_row = public_decision(&tasks, &next);
                Ok((next, pub_row))
            })
            .await?;
            publish_attribution_notice(app, &updated_row, "applied", true);
            Ok(public_row)
        }
        Err(error) => {
            let root = app.data_root.clone();
            let row_fail = row.clone();
            let msg: String = error.chars().take(200).collect();
            if let Ok(failed_row) = blocking(move || {
                let mut tasks = open_task_store(&root)?;
                let mut next = row_fail;
                next["state"] = json!("failed");
                next["lastError"] = json!(msg);
                store_set(&mut tasks, "attr-decision", &decision_id, &next)?;
                Ok(next)
            })
            .await
            {
                publish_attribution_notice(app, &failed_row, "failed", false);
            }
            Err(error)
        }
    }
}

async fn attribution_resolve(
    app: &Arc<App>,
    payload: &Value,
    defer: bool,
) -> Result<Value, String> {
    let shell_id = payload["shellId"].as_str().unwrap_or("").to_owned();
    let decision_id = payload["decisionId"].as_str().unwrap_or("").to_owned();
    let target_state = if defer { "deferred" } else { "dismissed" };
    let root = app.data_root.clone();
    let (updated_row, public_row, changed) = blocking(move || {
        let mut tasks = open_task_store(&root)?;
        let row = lookup_decision(&tasks, &shell_id, &decision_id)?;
        let cur_state = row["state"].as_str().unwrap_or("");
        if cur_state == target_state {
            let pub_row = public_decision(&tasks, &row);
            return Ok((row, pub_row, false));
        }
        if !is_decision_open(cur_state) {
            return Err(rule_err(
                "attribution_decision_resolved",
                409,
                "This suggestion is already resolved",
                None,
                None,
            ));
        }
        let mut next = row.clone();
        next["state"] = json!(target_state);
        let now = now_ms();
        if defer {
            next["deferredAt"] = json!(now);
        } else {
            next["resolvedAt"] = json!(now);
        }
        store_set(&mut tasks, "attr-decision", &decision_id, &next)?;
        let pub_row = public_decision(&tasks, &next);
        Ok((next, pub_row, true))
    })
    .await?;
    if changed {
        publish_attribution_notice(app, &updated_row, target_state, false);
    }
    Ok(public_row)
}

async fn attribution_undo(app: &Arc<App>, payload: &Value) -> Result<Value, String> {
    let shell_id = payload["shellId"].as_str().unwrap_or("").to_owned();
    let decision_id = payload["decisionId"].as_str().unwrap_or("").to_owned();
    let root = app.data_root.clone();
    let sh = shell_id.clone();
    let dec = decision_id.clone();
    let (already, row) = blocking(move || {
        let tasks = open_task_store(&root)?;
        let row = lookup_decision(&tasks, &sh, &dec)?;
        if row["state"].as_str() == Some("reverted") {
            return Ok((Some(public_decision(&tasks, &row)), row));
        }
        if row["state"].as_str() != Some("applied") || !row["apply"].is_object() {
            return Err(rule_err(
                "attribution_decision_not_applied",
                409,
                "Nothing to undo",
                None,
                None,
            ));
        }
        Ok((None, row))
    })
    .await?;

    if let Some(done) = already {
        return Ok(done);
    }

    if row["apply"]["kind"].as_str() == Some("overlay") {
        let op_id = row["apply"]["operationId"]
            .as_str()
            .unwrap_or("")
            .to_owned();
        let op_status = {
            let root = app.data_root.clone();
            let op_id_check = op_id.clone();
            blocking(move || {
                let mut tasks = open_task_store(&root)?;
                let (_, op_row) = find_operation_entry(&mut tasks, &op_id_check)?;
                Ok(op_row["status"].as_str().unwrap_or("").to_owned())
            })
            .await?
        };
        if op_status != "reverted" {
            task_operations_undo(
                app,
                &json!({
                    "op": "task-operations-undo",
                    "operationId": op_id,
                    "clientMsgId": format!("undo_{decision_id}"),
                }),
            )
            .await?;
        }
    } else {
        // Identity undo: restore shell cursor back to fromTaskId if it hasn't moved on.
        let root = app.data_root.clone();
        let sh = shell_id.clone();
        let from_tid = row["fromTaskId"].as_str().map(str::to_owned);
        let to_tid = row["toTaskId"].as_str().unwrap_or("").to_owned();
        blocking(move || {
            let mut tasks = open_task_store(&root)?;
            let shell = store_get(&tasks, "shell", &sh)?;
            if !shell.is_object() || shell["currentTaskId"].as_str() != Some(to_tid.as_str()) {
                return Err(rule_err(
                    "attribution_undo_conflict",
                    409,
                    "The conversation moved on; this change cannot be undone",
                    None,
                    None,
                ));
            }
            let mut next_shell = shell;
            next_shell["currentTaskId"] = from_tid.map(Value::String).unwrap_or(Value::Null);
            next_shell["cursorVersion"] =
                json!(next_shell["cursorVersion"].as_i64().unwrap_or(0) + 1);
            next_shell["updatedAt"] = json!(now_ms());
            store_set(&mut tasks, "shell", &sh, &next_shell)
        })
        .await?;
    }

    let root = app.data_root.clone();
    let row_rev = row.clone();
    let (updated_row, public_row) = blocking(move || {
        let mut tasks = open_task_store(&root)?;
        let mut next = row_rev;
        next["state"] = json!("reverted");
        next["resolvedAt"] = json!(now_ms());
        store_set(&mut tasks, "attr-decision", &decision_id, &next)?;
        let pub_row = public_decision(&tasks, &next);
        Ok((next, pub_row))
    })
    .await?;
    publish_attribution_notice(app, &updated_row, "reverted", false);
    Ok(public_row)
}

// ── 4. Independent Continuations (6 ops) ────────────────────────────────────

fn is_continuation_terminal(state: &str) -> bool {
    CONTINUATION_TERMINAL.contains(&state)
}

fn public_continuation(op: &Value) -> Value {
    if !op.is_object() {
        return Value::Null;
    }
    let state = op["state"].as_str().unwrap_or("");
    let mut out = Map::new();
    for key in [
        "id",
        "taskId",
        "shellId",
        "state",
        "sourceSessionId",
        "createdAt",
        "updatedAt",
    ] {
        out.insert(key.to_owned(), op.get(key).cloned().unwrap_or(Value::Null));
    }
    for key in [
        "phase",
        "reason",
        "targetSessionId",
        "detail",
        "manifest",
        "cleanup",
        "error",
        "appliedAt",
        "cancelledAt",
    ] {
        out.insert(key.to_owned(), op.get(key).cloned().unwrap_or(Value::Null));
    }
    out.insert("epoch".to_owned(), json!(op["epoch"].as_i64().unwrap_or(1)));
    let events = op["events"]
        .as_array()
        .map(|arr| {
            let start = arr.len().saturating_sub(20);
            Value::Array(arr[start..].to_vec())
        })
        .unwrap_or_else(|| json!([]));
    out.insert("events".to_owned(), events);
    out.insert(
        "capabilities".to_owned(),
        json!({
            "cancel": !is_continuation_terminal(state),
            "apply": state == "ready",
            "retry": state == "needs_attention",
        }),
    );
    Value::Object(out)
}

fn save_continuation(
    tasks: &mut TaskStore,
    mut op: Value,
    note: Option<Value>,
) -> Result<Value, String> {
    let now = now_ms();
    if let Some(mut event) = note {
        let mut events = op["events"].as_array().cloned().unwrap_or_default();
        if let Some(map) = event.as_object_mut() {
            map.insert("at".into(), json!(now));
        }
        events.push(event);
        if events.len() > 20 {
            let drain = events.len() - 20;
            events.drain(..drain);
        }
        op["events"] = Value::Array(events);
    }
    op["updatedAt"] = json!(now);
    let id = op["id"].as_str().unwrap_or("").to_owned();
    store_set(tasks, "independent", &id, &op)?;
    Ok(op)
}

fn task_is_independent(tasks: &TaskStore, task: &Value) -> bool {
    let Some(sid) = task["sessionId"].as_str().filter(|s| !s.is_empty()) else {
        return false;
    };
    let Some(owner_shell_id) = task["ownerShellId"].as_str().filter(|s| !s.is_empty()) else {
        return false;
    };
    let Ok(shell) = store_get(tasks, "shell", owner_shell_id) else {
        return false;
    };
    shell.is_object() && shell["sourceSessionId"].as_str() != Some(sid)
}

fn lookup_continuation(tasks: &TaskStore, id: &str) -> Result<Value, String> {
    let op = store_get(tasks, "independent", id)?;
    if !op.is_object() {
        return Err(rule_err(
            "continuation_not_found",
            404,
            "Continuation request not found",
            None,
            None,
        ));
    }
    Ok(op)
}

async fn check_session_busy_reason(app: &App, session_id: &str) -> Option<&'static str> {
    if session_id.is_empty() {
        return None;
    }
    let state = owner::task_state(app, session_id).await.ok();
    if state
        .as_ref()
        .and_then(|s| s.get("pendingUserInput"))
        .is_some_and(|p| p.is_object() && p["resolved"] != true)
    {
        return Some("awaiting_answer");
    }
    let live = owner::live(app, session_id).await;
    if live["streaming"] == true || live["working"] == true {
        return Some("turn_busy");
    }
    let root = app.data_root.clone();
    let sid = session_id.to_owned();
    let queued = blocking(move || {
        let frame =
            orchestration_store::chat_queue_snapshot(&root.join("orchestration.sqlite"), &sid)?;
        let has_items = matches!(frame.get("items"), Some(V::Array(items)) if !items.is_empty());
        let has_active = frame
            .get("active")
            .is_some_and(|v| !matches!(v, V::Null | V::Undefined));
        Ok(has_items || has_active)
    })
    .await
    .unwrap_or(false);
    if queued {
        return Some("queued_work");
    }
    None
}

async fn advance_continuation(app: &Arc<App>, op_id: &str) -> Result<Value, String> {
    let root = app.data_root.clone();
    let id_read = op_id.to_owned();
    let (current, task) = blocking(move || {
        let tasks = open_task_store(&root)?;
        let current = store_get(&tasks, "independent", &id_read)?;
        if !current.is_object() {
            return Ok((Value::Null, Value::Null));
        }
        let task_id = current["taskId"].as_str().unwrap_or("");
        let task = store_get(&tasks, "task", task_id)?;
        Ok((current, task))
    })
    .await?;

    if !current.is_object() || is_continuation_terminal(current["state"].as_str().unwrap_or("")) {
        return Ok(current);
    }

    if !task.is_object() {
        let root = app.data_root.clone();
        return blocking(move || {
            let mut tasks = open_task_store(&root)?;
            let age = now_ms().saturating_sub(sort_key_i64(&current, "createdAt"));
            let mut next = current.clone();
            if age < 60_000 {
                next["state"] = json!("waiting");
                next["reason"] = json!("task_pending");
                save_continuation(&mut tasks, next, None)
            } else {
                next["state"] = json!("needs_attention");
                next["phase"] = json!("task_missing");
                next["reason"] = json!("task_unknown");
                next["error"] = json!({ "code": "task_not_found" });
                save_continuation(&mut tasks, next, Some(json!({ "type": "task_missing" })))
            }
        })
        .await;
    }

    // Check live execution state before entering blocking workspace probe.
    let source_sid = task["sessionId"].as_str().unwrap_or("").to_owned();
    let busy_reason = check_session_busy_reason(app, &source_sid).await;

    let root = app.data_root.clone();
    let source_rec = owner::read_record(app, &source_sid)
        .await
        .unwrap_or(Value::Null);

    owner::write_records(app, move |session_records| {
        let mut tasks = open_task_store(&root)?;
        let current = store_get(&tasks, "independent", current["id"].as_str().unwrap_or(""))?;
        if !current.is_object() || is_continuation_terminal(current["state"].as_str().unwrap_or(""))
        {
            return Ok(current);
        }
        let task_id = current["taskId"].as_str().unwrap_or("").to_owned();
        let task = store_get(&tasks, "task", &task_id)?;
        if !task.is_object() {
            return Ok(current);
        }
        if task_is_independent(&tasks, &task) {
            let mut next = current;
            next["state"] = json!("failed");
            next["phase"] = json!("already_independent");
            next["reason"] = json!("already_independent");
            next["error"] = json!({ "code": "already_independent" });
            return save_continuation(
                &mut tasks,
                next,
                Some(json!({ "type": "already_independent" })),
            );
        }

        let board = read_board(&root);
        if is_board_deleted(&board, &task_id) {
            let mut next = current;
            next["state"] = json!("needs_attention");
            next["phase"] = json!("blocked");
            next["reason"] = json!("task_deleted");
            next["error"] = json!({ "code": "task_deleted" });
            return save_continuation(&mut tasks, next, None);
        }
        if is_board_archived(&board, &task_id) {
            let mut next = current;
            next["state"] = json!("needs_attention");
            next["phase"] = json!("blocked");
            next["reason"] = json!("task_archived");
            next["error"] = json!({ "code": "task_archived" });
            return save_continuation(&mut tasks, next, None);
        }
        if let Some(reason) = busy_reason {
            let mut next = current;
            next["state"] = json!("waiting");
            next["phase"] = json!("waiting");
            next["reason"] = json!(reason);
            next["detail"] = Value::Null;
            next["error"] = Value::Null;
            return save_continuation(&mut tasks, next, None);
        }

        // Probe directory & git workspace baseline.
        let dir_id = task["dirId"].as_str().unwrap_or("").to_owned();
        let directory = if dir_id.is_empty() {
            None
        } else {
            session_records
                .directory(&JsString::from(dir_id.as_str()))?
                .map(|d| js::to_serde(&d))
        };
        let Some(directory) = directory else {
            let mut next = current;
            next["state"] = json!("needs_attention");
            next["phase"] = json!("blocked");
            next["reason"] = json!("directory_missing");
            next["error"] = json!({ "code": "directory_missing" });
            return save_continuation(&mut tasks, next, None);
        };
        let dir_path = directory["path"].as_str().unwrap_or("");
        let base_branch = directory["baseBranch"].as_str().unwrap_or("").to_owned();
        let wt_path = source_rec["worktreePath"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .filter(|p| p.is_dir());

        let mut code_commit: Option<String> = None;
        let mut source_workspace: Option<String> = None;
        if let Some(wt) = wt_path.as_ref() {
            source_workspace = Some(wt.to_string_lossy().into_owned());
            if let Ok(status) = git_cmd(wt, &["status", "--porcelain"]) {
                if !status.is_empty() {
                    let mut next = current;
                    next["state"] = json!("waiting");
                    next["phase"] = json!("waiting");
                    next["reason"] = json!("uncommitted_changes");
                    next["detail"] = Value::Null;
                    next["error"] = Value::Null;
                    return save_continuation(&mut tasks, next, None);
                }
            }
            if !base_branch.is_empty() {
                if let Ok(ahead_raw) = git_cmd(
                    wt,
                    &[
                        "rev-list",
                        "--count",
                        &format!("refs/heads/{base_branch}..HEAD"),
                    ],
                ) {
                    let ahead: i64 = ahead_raw.trim().parse().unwrap_or(0);
                    if ahead > 0 {
                        let mut next = current;
                        next["state"] = json!("waiting");
                        next["phase"] = json!("waiting");
                        next["reason"] = json!("undelivered_changes");
                        next["detail"] = json!({ "ahead": ahead });
                        next["error"] = Value::Null;
                        return save_continuation(&mut tasks, next, None);
                    }
                }
            }
            code_commit = git_cmd(wt, &["rev-parse", "--verify", "HEAD"]).ok();
        } else if !dir_path.is_empty() && Path::new(dir_path).is_dir() && !base_branch.is_empty() {
            code_commit = git_cmd(
                Path::new(dir_path),
                &[
                    "rev-parse",
                    "--verify",
                    &format!("refs/heads/{base_branch}"),
                ],
            )
            .ok();
        }

        // Transition to preparing and allocate target execution session.
        let mut preparing = current;
        preparing["state"] = json!("preparing");
        preparing["phase"] = json!("preparing");
        preparing["reason"] = Value::Null;
        preparing["error"] = Value::Null;
        let preparing =
            save_continuation(&mut tasks, preparing, Some(json!({ "type": "preparing" })))?;

        let epoch = preparing["epoch"].as_i64().unwrap_or(1);
        let short_tid = task_id.strip_prefix("tsk_").unwrap_or(&task_id);
        let short_prefix: String = short_tid.chars().take(20).collect();
        let target_session_id = preparing["targetSessionId"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("task-{short_prefix}-x{epoch}"));

        let owned_msgs: Vec<Value> = read_transcript_values(&root, &source_sid)
            .into_iter()
            .filter(|m| m["taskId"].as_str() == Some(task_id.as_str()))
            .collect();
        let tail_start = owned_msgs.len().saturating_sub(10);
        let imported_messages: Vec<String> = owned_msgs[tail_start..]
            .iter()
            .filter_map(|m| m["id"].as_str().map(|mid| format!("{source_sid}:{mid}")))
            .collect();

        let manifest = json!({
            "codeCommit": code_commit,
            "baseBranch": if base_branch.is_empty() { Value::Null } else { json!(base_branch) },
            "sourceSessionId": source_sid,
            "sourceWorkspace": source_workspace,
            "attributionRevision": task.get("cursorVersion").cloned().unwrap_or(Value::Null),
            "roleSnapshotId": Value::Null,
            "snapshotId": Value::Null,
            "importedMessages": imported_messages,
        });

        let mut with_manifest = preparing;
        with_manifest["targetSessionId"] = json!(target_session_id);
        with_manifest["manifest"] = manifest;
        let with_manifest = save_continuation(
            &mut tasks,
            with_manifest,
            Some(json!({ "type": "manifest", "commit": code_commit })),
        )?;

        // Create target session record in SessionRecords if absent.
        let target_key = JsString::from(target_session_id.as_str());
        let created_target = owner::transact_session(
            session_records,
            "task-shell.independent-prepare",
            &target_session_id,
            |tables| {
                if tables.sessions.get(&target_key).is_some() {
                    return Ok(false);
                }
                let created_iso = iso_timestamp_now();
                let cli = task["runtime"]["cli"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .or_else(|| source_rec["cli"].as_str().filter(|s| !s.is_empty()))
                    .unwrap_or("claude");
                let wt = Path::new(dir_path)
                    .join(WORKTREE_SUBDIR)
                    .join(&target_session_id);
                let branch = format!("multicc/{target_session_id}");
                let mut rec = json!({
                    "id": target_session_id,
                    "dirId": dir_id,
                    "kind": "chat",
                    "cli": cli,
                    "label": task["title"].as_str().filter(|s| !s.is_empty()).unwrap_or("新任务"),
                    "taskBoundTaskId": task_id,
                    "autoContinue": true,
                    "autoCommit": true,
                    "workspaceState": "planned",
                    "workspaceBaseCommit": code_commit,
                    "worktreePath": wt.to_string_lossy(),
                    "branch": branch,
                    "createdAt": created_iso,
                    "lastWorkAt": created_iso,
                });
                for key in [
                    "model",
                    "effort",
                    "provider",
                    "providerSelection",
                    "agent",
                    "rolePrompt",
                    "claudeWorkflow",
                    "preferSubtasks",
                    "subagent",
                    "cliAccounts",
                ] {
                    let val = task
                        .get("runtime")
                        .and_then(|r| r.get(key))
                        .filter(|v| !v.is_null())
                        .or_else(|| source_rec.get(key).filter(|v| !v.is_null()));
                    if let Some(val) = val {
                        rec[key] = val.clone();
                    }
                }
                tables.sessions.insert(js::from_serde(&rec))?;
                Ok(true)
            },
        )?;

        let mut ready = with_manifest;
        if created_target {
            ready["created"] = json!(true);
            ready = save_continuation(
                &mut tasks,
                ready,
                Some(json!({
                    "type": "execution_created",
                    "targetSessionId": target_session_id,
                })),
            )?;
        }
        ready["state"] = json!("ready");
        ready["phase"] = json!("ready");
        ready["reason"] = Value::Null;
        ready["error"] = Value::Null;
        save_continuation(&mut tasks, ready, Some(json!({ "type": "ready" })))
    })
    .await
}

async fn independent_request(app: &Arc<App>, payload: &Value) -> Result<Value, String> {
    let client_msg_id = valid_id(&payload["clientMsgId"])
        .ok_or_else(|| rule_err("invalid_input", 400, "invalid clientMsgId", None, None))?;
    let shell_id = payload["shellId"].as_str().unwrap_or("").to_owned();
    let task_id = payload["taskId"].as_str().unwrap_or("").to_owned();
    let root = app.data_root.clone();

    enum RequestOutcome {
        Existing(Value),
        Created(String),
    }

    let outcome = blocking(move || {
        let mut tasks = open_task_store(&root)?;
        if store_get(&tasks, "shell", &shell_id)?.is_null() {
            return Err(rule_err(
                "task_shell_not_found",
                404,
                "Task shell not found",
                None,
                None,
            ));
        }
        if store_get(&tasks, "link", &format!("{shell_id}:{task_id}"))?.is_null() {
            return Err(rule_err(
                "task_not_linked",
                403,
                "This task is not part of the conversation",
                None,
                None,
            ));
        }
        let task = store_get(&tasks, "task", &task_id)?;
        if !task.is_object() {
            return Err(rule_err(
                "task_not_found",
                404,
                "Task not found",
                None,
                None,
            ));
        }
        let key = id_hash("ind_", &json!([task_id, client_msg_id]), 32);
        let existing = store_get(&tasks, "independent", &key)?;
        if existing.is_object() {
            return Ok(RequestOutcome::Existing(public_continuation(&existing)));
        }
        let all = store_list(&mut tasks, "independent")?;
        if let Some(open) = all.into_iter().find(|r| {
            r["taskId"].as_str() == Some(task_id.as_str())
                && !is_continuation_terminal(r["state"].as_str().unwrap_or(""))
        }) {
            return Ok(RequestOutcome::Existing(public_continuation(&open)));
        }
        if task_is_independent(&tasks, &task) {
            return Err(rule_err(
                "already_independent",
                409,
                "This task already has its own execution",
                None,
                None,
            ));
        }
        let board = read_board(&root);
        if is_board_deleted(&board, &task_id) {
            return Err(rule_err(
                "task_not_found",
                404,
                "Task not found",
                None,
                None,
            ));
        }

        let epoch = task["executionEpoch"].as_i64().unwrap_or(0) + 1;
        let op = json!({
            "id": key,
            "taskId": task_id,
            "shellId": shell_id,
            "sourceSessionId": task["sessionId"],
            "epoch": epoch,
            "state": "requested",
            "phase": "requested",
            "events": [],
            "clientMsgId": client_msg_id,
            "createdAt": now_ms(),
        });
        save_continuation(&mut tasks, op, Some(json!({ "type": "requested" })))?;
        Ok(RequestOutcome::Created(key))
    })
    .await?;

    match outcome {
        RequestOutcome::Existing(existing) => Ok(existing),
        RequestOutcome::Created(id) => {
            let advanced = advance_continuation(app, &id).await?;
            Ok(public_continuation(&advanced))
        }
    }
}

async fn independent_list(app: &Arc<App>, payload: &Value) -> Result<Value, String> {
    let shell_id = payload["shellId"].as_str().unwrap_or("").to_owned();
    let root = app.data_root.clone();
    blocking(move || {
        let mut tasks = open_task_store(&root)?;
        let mut rows: Vec<Value> = store_list(&mut tasks, "independent")?
            .into_iter()
            .filter(|op| shell_id.is_empty() || op["shellId"].as_str() == Some(shell_id.as_str()))
            .collect();
        rows.sort_by_key(|r| Reverse(sort_key_i64(r, "createdAt")));
        let out: Vec<Value> = rows.iter().map(public_continuation).collect();
        Ok(Value::Array(out))
    })
    .await
}

async fn independent_get(app: &Arc<App>, payload: &Value) -> Result<Value, String> {
    let continuation_id = payload["continuationId"].as_str().unwrap_or("").to_owned();
    let root = app.data_root.clone();
    blocking(move || {
        let tasks = open_task_store(&root)?;
        let op = lookup_continuation(&tasks, &continuation_id)?;
        Ok(public_continuation(&op))
    })
    .await
}

async fn independent_apply(app: &Arc<App>, payload: &Value) -> Result<Value, String> {
    let continuation_id = payload["continuationId"].as_str().unwrap_or("").to_owned();
    let root = app.data_root.clone();
    let cid = continuation_id.clone();

    let (already, op, task) = blocking(move || {
        let tasks = open_task_store(&root)?;
        let op = lookup_continuation(&tasks, &cid)?;
        if op["state"].as_str() == Some("applied") {
            return Ok((Some(public_continuation(&op)), op, Value::Null));
        }
        if op["state"].as_str() != Some("ready") {
            return Err(rule_err(
                "continuation_not_ready",
                409,
                "This request is not ready to apply",
                None,
                None,
            ));
        }
        let task = store_get(&tasks, "task", op["taskId"].as_str().unwrap_or(""))?;
        if !task.is_object() {
            return Err(rule_err(
                "task_not_found",
                404,
                "Task not found",
                None,
                None,
            ));
        }
        if task["sessionId"] != op["sourceSessionId"] {
            return Err(rule_err(
                "continuation_source_changed",
                409,
                "This task already moved to another execution",
                None,
                None,
            ));
        }
        Ok((None, op, task))
    })
    .await?;

    if let Some(done) = already {
        return Ok(done);
    }

    let source_sid = task["sessionId"].as_str().unwrap_or("").to_owned();
    if check_session_busy_reason(app, &source_sid).await.is_some() {
        return Err(rule_err(
            "turn_busy",
            409,
            "Wait for the running work to finish before switching",
            None,
            None,
        ));
    }

    let target_sid = op["targetSessionId"].as_str().unwrap_or("").to_owned();
    let target_rec = owner::read_record(app, &target_sid).await?;
    if !target_rec.is_object() || target_rec["taskBoundTaskId"] != task["id"] {
        return Err(rule_err(
            "continuation_target_missing",
            409,
            "The prepared execution is gone",
            None,
            None,
        ));
    }

    let root = app.data_root.clone();
    let applied = blocking(move || {
        let mut tasks = open_task_store(&root)?;
        let now = now_ms();
        let (applied_op, updated_task) = with_tx(&mut tasks, |tx| {
            let fresh = store_get(tx, "task", op["taskId"].as_str().unwrap_or(""))?;
            if !fresh.is_object() || fresh["sessionId"] != op["sourceSessionId"] {
                return Err(rule_err(
                    "continuation_source_changed",
                    409,
                    "This task already moved to another execution",
                    None,
                    None,
                ));
            }
            let mut prev = fresh["previousExecutions"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            if prev.len() > 4 {
                let drain = prev.len() - 4;
                prev.drain(..drain);
            }
            prev.push(json!({
                "sessionId": op["sourceSessionId"],
                "at": now,
                "reason": "independent-continue",
            }));

            let mut next_task = fresh.clone();
            next_task["sessionId"] = op["targetSessionId"].clone();
            next_task["ready"] = json!(true);
            next_task["executionEpoch"] = op["epoch"].clone();
            next_task["independentAt"] = json!(now);
            next_task["previousExecutions"] = Value::Array(prev);
            next_task["independentFrom"] = json!({
                "sessionId": op["sourceSessionId"],
                "codeCommit": op["manifest"]["codeCommit"],
                "sourceWorkspace": op["manifest"]["sourceWorkspace"],
            });
            if fresh["chatSessionId"] == op["sourceSessionId"] {
                next_task["chatSessionId"] = op["targetSessionId"].clone();
            }
            let tid = fresh["id"].as_str().unwrap_or("").to_owned();
            store_set(tx, "task", &tid, &next_task)?;

            let sh_id = op["shellId"].as_str().unwrap_or("");
            if !sh_id.is_empty() {
                store_set(
                    tx,
                    "link",
                    &format!("{sh_id}:{tid}"),
                    &json!({ "shellId": sh_id, "taskId": tid }),
                )?;
            }

            let mut next_op = op.clone();
            next_op["state"] = json!("applied");
            next_op["phase"] = json!("applied");
            next_op["appliedAt"] = json!(now);
            next_op["reason"] = Value::Null;
            next_op["error"] = Value::Null;
            let saved_op = save_continuation(tx, next_op, Some(json!({ "type": "applied" })))?;
            Ok((saved_op, next_task))
        })?;

        let board_file = root.join("task_board.json");
        let mut board_doc = read_board(&root);
        let _ = first_tasks::index(&board_file, &mut board_doc, &updated_task);
        Ok(public_continuation(&applied_op))
    })
    .await?;

    Ok(applied)
}

async fn independent_cancel(app: &Arc<App>, payload: &Value) -> Result<Value, String> {
    let continuation_id = payload["continuationId"].as_str().unwrap_or("").to_owned();
    let root = app.data_root.clone();
    let cid = continuation_id.clone();

    let (already, op) = blocking(move || {
        let tasks = open_task_store(&root)?;
        let op = lookup_continuation(&tasks, &cid)?;
        if op["state"].as_str() == Some("cancelled") {
            return Ok((Some(public_continuation(&op)), op));
        }
        if op["state"].as_str() == Some("applied") {
            return Err(rule_err(
                "continuation_applied",
                409,
                "An applied switch is not cancelled",
                None,
                None,
            ));
        }
        Ok((None, op))
    })
    .await?;

    if let Some(done) = already {
        return Ok(done);
    }

    let target_sid = op["targetSessionId"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let created = op["created"] == true;
    let target_busy = match target_sid.as_deref() {
        Some(sid) if created => check_session_busy_reason(app, sid).await.is_some(),
        _ => false,
    };

    let root = app.data_root.clone();
    owner::write_records(app, move |session_records| {
        let mut tasks = open_task_store(&root)?;
        let mut next_op = op.clone();
        let cleanup = match target_sid.as_deref() {
            Some(sid) if created => {
                let task_id = op["taskId"].as_str().unwrap_or("");
                let other_users: Vec<String> = store_list(&mut tasks, "task")?
                    .into_iter()
                    .filter(|t| {
                        t["id"].as_str() != Some(task_id) && t["sessionId"].as_str() == Some(sid)
                    })
                    .filter_map(|t| t["id"].as_str().map(str::to_owned))
                    .take(10)
                    .collect();
                let has_history = !read_transcript_values(&root, sid).is_empty();
                if !other_users.is_empty() {
                    next_op["detail"] = json!({ "tasks": other_users });
                }
                if target_busy || has_history || !other_users.is_empty() {
                    "kept".to_owned()
                } else {
                    let key = JsString::from(sid);
                    let removed = owner::transact_session(
                        session_records,
                        "task-shell.independent-cancel",
                        sid,
                        |tables| Ok(tables.sessions.remove(&key).is_some()),
                    )
                    .unwrap_or(false);
                    if removed {
                        "removed".to_owned()
                    } else {
                        "kept".to_owned()
                    }
                }
            }
            Some(_) => "kept".to_owned(),
            None => "none".to_owned(),
        };

        next_op["state"] = json!("cancelled");
        next_op["phase"] = json!("cancelled");
        next_op["cancelledAt"] = json!(now_ms());
        next_op["cleanup"] = json!(cleanup);
        next_op["reason"] = Value::Null;
        let saved = save_continuation(
            &mut tasks,
            next_op,
            Some(json!({ "type": "cancelled", "cleanup": cleanup })),
        )?;
        Ok(public_continuation(&saved))
    })
    .await
}

async fn independent_retry(app: &Arc<App>, payload: &Value) -> Result<Value, String> {
    let continuation_id = payload["continuationId"].as_str().unwrap_or("").to_owned();
    let root = app.data_root.clone();
    let cid = continuation_id.clone();

    blocking(move || {
        let mut tasks = open_task_store(&root)?;
        let op = lookup_continuation(&tasks, &cid)?;
        if op["state"].as_str() != Some("needs_attention") {
            return Err(rule_err(
                "continuation_not_retryable",
                409,
                "Only a blocked request can be retried",
                None,
                None,
            ));
        }
        let mut next = op;
        next["state"] = json!("requested");
        next["phase"] = json!("requested");
        next["reason"] = Value::Null;
        next["error"] = Value::Null;
        next["detail"] = Value::Null;
        save_continuation(&mut tasks, next, Some(json!({ "type": "retry" })))?;
        Ok(())
    })
    .await?;

    let advanced = advance_continuation(app, &continuation_id).await?;
    Ok(public_continuation(&advanced))
}

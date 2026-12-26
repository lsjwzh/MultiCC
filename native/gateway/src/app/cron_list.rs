//! The legacy GET migrates rules to fixed task-shell identities before rendering.
use super::{
    express::{self, RequestCtx},
    App, Route,
};
use axum::{
    body::Body,
    http::{Method, Response},
};

use multicc_core::{
    cli_switch,
    http_gate::encode_uri_component,
    js::{self, serde::truthy},
    session_records::{self, SessionRecords},
    state_file,
    task_domain::{normalize, repository, text},
    task_store::TaskStore,
};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TaskScheduleMeta {
    pub cron_job_id: String,
    pub enabled: bool,
}

pub(crate) fn store_path(root: &Path, package: &Path) -> PathBuf {
    let path = root.join("scheduled_tasks.json");
    let legacy = package.join("plugins/cron/scheduled_tasks.json");
    if !path.exists() && legacy.exists() {
        legacy
    } else {
        path
    }
}

/// Build a lookup map of `taskId -> TaskScheduleMeta` from `scheduled_tasks.json`
/// so Air task projections can mark both legacy and newly created cron-bound tasks.
pub(crate) fn bound_task_schedules(
    root: &Path,
    package: &Path,
) -> HashMap<String, TaskScheduleMeta> {
    struct CachedSchedules {
        path: std::path::PathBuf,
        stamp: Option<(std::time::SystemTime, u64)>,
        map: HashMap<String, TaskScheduleMeta>,
    }
    static CACHE: std::sync::OnceLock<std::sync::Mutex<Option<CachedSchedules>>> =
        std::sync::OnceLock::new();
    let source = store_path(root, package);
    let stamp = std::fs::metadata(&source)
        .ok()
        .and_then(|meta| Some((meta.modified().ok()?, meta.len())));
    let lock = CACHE.get_or_init(|| std::sync::Mutex::new(None));
    if let Ok(guard) = lock.lock() {
        if let Some(cached) = guard.as_ref() {
            if cached.path == source && cached.stamp == stamp {
                return cached.map.clone();
            }
        }
    }
    let Ok(bytes) = std::fs::read(&source) else {
        return HashMap::new();
    };
    let Ok(Value::Array(rules)) = serde_json::from_slice::<Value>(&bytes) else {
        return HashMap::new();
    };
    let mut out: HashMap<String, TaskScheduleMeta> = HashMap::new();
    for rule in rules {
        if rule["kind"].as_str() == Some("script") {
            continue;
        }
        let task_id = rule["taskId"].as_str().unwrap_or("").trim();
        let cron_id = rule["id"].as_str().unwrap_or("").trim();
        if task_id.is_empty() || cron_id.is_empty() {
            continue;
        }
        let enabled = truthy(&rule["enabled"]);
        out.entry(task_id.to_owned())
            .and_modify(|meta| {
                if enabled && !meta.enabled {
                    meta.cron_job_id = cron_id.to_owned();
                    meta.enabled = true;
                }
            })
            .or_insert_with(|| TaskScheduleMeta {
                cron_job_id: cron_id.to_owned(),
                enabled,
            });
    }
    if let Ok(mut guard) = lock.lock() {
        *guard = Some(CachedSchedules {
            path: source,
            stamp,
            map: out.clone(),
        });
    }
    out
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Read {
    List,
    Create,
    Calendar,
    Runs,
    Run,
    Rebind,
    Modify,
}

pub(crate) fn claim(method: &Method, path: &str) -> Option<Route> {
    if !matches!(
        method.as_str(),
        "GET" | "HEAD" | "OPTIONS" | "POST" | "DELETE" | "PATCH"
    ) {
        return None;
    }
    let path = path.strip_prefix("/api/")?;
    let mut parts = path.strip_suffix('/').unwrap_or(path).split('/');
    if !parts.next()?.eq_ignore_ascii_case("cron") {
        return None;
    }
    let read = match (parts.next(), parts.next(), parts.next()) {
        (None, None, None) if method == Method::POST => Read::Create,
        (Some(id), Some(end), None)
            if !id.is_empty()
                && (end.eq_ignore_ascii_case("run") || end.eq_ignore_ascii_case("rebind"))
                && (method == Method::POST || method == Method::OPTIONS) =>
        {
            if end.eq_ignore_ascii_case("rebind") {
                Read::Rebind
            } else {
                Read::Run
            }
        }
        (Some(id), None, None)
            if !id.is_empty()
                && (method == Method::PATCH
                    || method == Method::DELETE
                    || (method == Method::OPTIONS && !id.eq_ignore_ascii_case("calendar"))) =>
        {
            Read::Modify
        }
        _ if matches!(method.as_str(), "POST" | "PATCH" | "DELETE") => return None,
        (None, None, None) => Read::List,
        (Some(segment), None, None) if segment.eq_ignore_ascii_case("calendar") => Read::Calendar,
        (Some(id), Some(suffix), None) if !id.is_empty() && suffix.eq_ignore_ascii_case("runs") => {
            Read::Runs
        }
        _ => return None,
    };
    Some(Route::StandaloneCron(read))
}

pub(super) fn fallback(v: &Value, default: Value) -> Value {
    if truthy(v) {
        v.clone()
    } else {
        default
    }
}
pub(super) fn field(field: &str, min: u32, max: u32) -> Option<u64> {
    multicc_core::recurring::field(field, min, max)
}
pub(super) fn next_before(expr: &str, now: i64, end: Option<i64>) -> Option<i64> {
    multicc_core::recurring::Expression::parse(expr)?.next(now, end)
}
fn output_tail(v: &Value, limit: usize) -> js::JsValue {
    let raw = js::js_to_string(&js::from_serde(v));
    let n = raw.as_units().len();
    js::JsValue::String(raw.slice_units(n.saturating_sub(limit), n))
}
fn recent_runs(task: &Value, count: usize, limit: usize) -> Result<Vec<js::JsValue>, String> {
    let mut rows = Vec::new();
    for run in task["runs"]
        .as_array()
        .into_iter()
        .flatten()
        .rev()
        .take(count)
    {
        if run.is_null() {
            return Err("invalid run".into());
        }
        let mut row = js::from_serde(run);
        let output = &run["output"];
        if output
            .as_str()
            .is_some_and(|s| s.encode_utf16().count() > limit)
        {
            multicc_core::quota_guard::set(&mut row, "output", output_tail(output, limit));
        } else if let Some(items) = output.as_array().filter(|items| items.len() > limit) {
            let tail = items[items.len() - limit..]
                .iter()
                .map(js::from_serde)
                .collect();
            multicc_core::quota_guard::set(&mut row, "output", js::JsValue::Array(tail));
        }
        rows.push(row);
    }
    Ok(rows)
}

fn history(tasks: &[Value], id: &str) -> Result<(u16, js::JsValue), String> {
    let Some(t) = tasks.iter().find(|t| t["id"].as_str() == Some(id)) else {
        return Ok((404, js::from_serde(&json!({"error":"task not found"}))));
    };
    let mut fields = json!({"ok":true, "id":id});
    if let Some(name) = t.get("name") {
        fields["name"] = name.clone();
    }
    fields["runCount"] = fallback(&t["runCount"], json!(0));
    fields["lastRunAt"] = fallback(&t["lastRunAt"], Value::Null);
    fields["lastStatus"] = fallback(&t["lastStatus"], Value::Null);
    fields["limit"] = 20.into();
    let mut row = js::from_serde(&fields);
    multicc_core::quota_guard::set(
        &mut row,
        "runs",
        js::JsValue::Array(recent_runs(t, 20, 2000)?),
    );
    Ok((200, row))
}

/// A fire is only *accepted* when the prompt is delivered. When the pinned task
/// has since ended that fire's turn in error, return the reason to show instead
/// of the stale receipt. `None` keeps the stored status: scripts report their
/// own exit code, an `error` receipt already says so, and a task state older
/// than the fire belongs to an earlier turn.
fn failed_turn(t: &Value, s: &Value) -> Option<String> {
    if t["kind"] == "script" || t["lastStatus"] == "error" || s["runState"] != "error" {
        return None;
    }
    if s["runStateAt"].as_f64()? < t["lastRunAt"].as_f64()? {
        return None;
    }
    let reason = s["runError"].as_str().filter(|reason| !reason.is_empty());
    let text = match reason {
        Some(reason) => format!("目标任务本次执行失败：{reason}"),
        None => "目标任务本次执行失败".to_owned(),
    };
    Some(multicc_core::js::utf16_truncate(&text, 200))
}

fn view(t: &Value, dir: Option<&Value>, s: &Value, at: i64) -> Result<js::JsValue, String> {
    let script = t["kind"] == "script";
    let rt = &s["runtime"];
    let id = text(&t["taskId"]);
    let mut v = json!({});
    for k in ["id", "name", "dirId"] {
        if let Some(val) = t.get(k) {
            v[k] = val.clone();
        }
    }
    if let Some(name) = dir.map_or(Some(json!("(已删除)")), |d| d.get("name").cloned()) {
        v["dirName"] = name;
    }
    for (k, default) in [
        ("kind", json!("agent")),
        ("command", json!("")),
        ("scriptTimeoutMs", Value::Null),
    ] {
        v[k] = fallback(&t[k], default);
    }
    v["cli"] = if script {
        Value::Null
    } else {
        fallback(&rt["cli"], fallback(&t["cli"], json!("claude")))
    };
    for k in ["provider", "model", "effort"] {
        v[k] = if script {
            Value::Null
        } else {
            fallback(&rt[k], Value::Null)
        };
    }
    if script {
        v["prompt"] = json!("");
    } else if let Some(p) = t.get("prompt") {
        v["prompt"] = p.clone();
    }
    for k in ["cron", "createdAt"] {
        if let Some(val) = t.get(k) {
            v[k] = val.clone();
        }
    }
    v["enabled"] = truthy(&t["enabled"]).into();
    v["createdBy"] = fallback(&t["createdBy"], json!("user"));
    for k in [
        "lastRunAt",
        "lastStatus",
        "taskBindingBrokenAt",
        "lastReceiptId",
        "lastDecision",
    ] {
        v[k] = fallback(&t[k], Value::Null);
    }
    v["lastError"] = fallback(&t["lastError"], json!(""));
    // The stored status is the delivery receipt. If the pinned task has since
    // ended that fire's turn in error, show the outcome instead of "accepted".
    let failure = failed_turn(t, s);
    if let Some(error) = &failure {
        v["lastStatus"] = json!("error");
        v["lastError"] = json!(error);
    }
    v["lastSessionId"] = fallback(
        &t["taskSessionId"],
        fallback(&t["lastSessionId"], Value::Null),
    );
    v["lastExitCode"] = if script {
        t["lastExitCode"].clone()
    } else {
        Value::Null
    };
    v["taskId"] = if script {
        Value::Null
    } else {
        fallback(&t["taskId"], Value::Null)
    };
    if script {
        v["taskTitle"] = Value::Null;
    } else if let Some(title) = s.get("title").filter(|v| truthy(v)).or(t.get("name")) {
        v["taskTitle"] = title.clone();
    }
    v["taskStatus"] = if script {
        Value::Null
    } else {
        fallback(
            &s["status"],
            json!(if id.is_empty() { "binding" } else { "unknown" }),
        )
    };
    v["taskReadOnly"] = json!(s["readOnly"] == true);
    v["taskBindingError"] = if script {
        json!("")
    } else {
        fallback(&t["taskBindingError"], json!(""))
    };
    v["taskBindingBroken"] = json!(!script && truthy(&t["taskBindingError"]));
    v["taskRebindHistory"] = t["taskRebindHistory"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into();
    v["taskUrl"] = json!((!id.is_empty()).then(|| format!(
        "/air?task={}&dir={}",
        encode_uri_component(id),
        encode_uri_component(text(&t["dirId"]))
    )));
    v["runCount"] = fallback(&t["runCount"], json!(0));
    let mut recent = recent_runs(t, 10, 400)?;
    if let (Some(error), Some(row)) = (&failure, recent.first_mut()) {
        multicc_core::quota_guard::set(row, "status", js::JsValue::from("error"));
        multicc_core::quota_guard::set(row, "error", js::JsValue::from(error.as_str()));
    }
    v["nextRunAt"] = json!(if truthy(&t["enabled"]) {
        next_before(text(&t["cron"]), at, None)
    } else {
        None
    });
    let order = [
        "id",
        "name",
        "dirId",
        "dirName",
        "kind",
        "command",
        "scriptTimeoutMs",
        "cli",
        "provider",
        "model",
        "effort",
        "prompt",
        "cron",
        "enabled",
        "createdBy",
        "createdAt",
        "lastRunAt",
        "lastStatus",
        "lastError",
        "lastSessionId",
        "lastExitCode",
        "lastOutput",
        "taskId",
        "taskTitle",
        "taskStatus",
        "taskReadOnly",
        "taskBindingError",
        "taskBindingBroken",
        "taskBindingBrokenAt",
        "taskRebindHistory",
        "taskUrl",
        "lastReceiptId",
        "lastDecision",
        "runCount",
        "recentRuns",
        "nextRunAt",
    ];
    let mut fields = vec![];
    for k in order {
        let value = match k {
            "lastOutput" if script && truthy(&t["lastOutput"]) => {
                output_tail(&t["lastOutput"], 400)
            }
            "lastOutput" => js::JsValue::from(""),
            "recentRuns" => js::JsValue::Array(std::mem::take(&mut recent)),
            _ => {
                if let Some(val) = v.get(k) {
                    js::from_serde(val)
                } else {
                    continue;
                }
            }
        };
        fields.push((k, value));
    }
    Ok(js::JsValue::object(fields))
}
/// The pinned task was deleted from the board, or its execution session no
/// longer exists. The task-shell store keeps its rows after a deletion, so the
/// summary alone still reads as an active, writable task and the rule would
/// keep firing at a target that cannot receive the prompt, with no way to
/// rebind it from the UI (the button only shows for a binding error).
fn target_gone(board: &Value, id: &str, summary: &Value) -> bool {
    board["deletedTaskIds"]
        .as_array()
        .is_some_and(|deleted| deleted.iter().any(|gone| gone == id))
        || summary["sessionId"].is_null()
}

pub(super) struct Bindings<'a> {
    root: &'a Path,
    home: &'a Path,
    db: TaskStore,
    board: Value,
    owner: &'a SessionRecords,
    records: Vec<Value>,
}
impl<'a> Bindings<'a> {
    pub(super) fn open(
        root: &'a Path,
        home: &'a Path,
        owner: &'a SessionRecords,
    ) -> Result<Self, String> {
        let mut board = repository::read_board_snapshot(&root.join("task_board.json"))?;
        if board.is_null() {
            board = normalize::empty();
        }
        Ok(Self {
            root,
            home,
            board,
            owner,
            records: owner.read(|tables| tables.sessions.values().map(js::to_serde).collect())?,
            db: TaskStore::open(
                root.join("task-shells.sqlite")
                    .to_str()
                    .ok_or("invalid task store path")?,
            )?,
        })
    }
    fn summary(&self, id: &str) -> Result<Value, String> {
        let mut summary = self.db.schedule_summary(id, &self.board, &self.records)?;
        if summary["runtime"].is_object() {
            crate::ws_chat_native::session_list::normalize_provider(&mut summary["runtime"]);
        }
        Ok(summary)
    }
    pub(super) fn bind(&mut self, t: &mut Value, dir: Option<&Value>) -> Result<(), String> {
        let dir = dir.ok_or("目标目录不存在")?;
        if !truthy(&t["taskId"]) || t["taskBindingVersion"] != 1 {
            if let Some(sid) = t["lastSessionId"].as_str().map(str::to_owned) {
                let old = self.db.chat_task_for_session(&sid)?;
                if let Some(id) = old["id"].as_str() {
                    let summary = self.summary(id)?;
                    if summary["readOnly"] == false {
                        t["taskId"] = json!(id);
                        t["taskSessionId"] = fallback(&summary["sessionId"], json!(sid));
                    }
                }
            }
        }
        if let Some(id) = t["taskId"].as_str().filter(|s| !s.is_empty()) {
            let summary = self.summary(id)?;
            if summary.is_null() || target_gone(&self.board, id, &summary) {
                return Err("Task not found".into());
            }
            if summary["readOnly"] == true {
                return Err("固定任务已归档或只读".into());
            }
            t["taskSessionId"] = fallback(
                &summary["sessionId"],
                fallback(&t["taskSessionId"], Value::Null),
            );
        } else {
            let client = format!("cron-task:{}", text(&t["id"]));
            self.create_binding(t, dir, &client)?;
        }
        Self::clear_binding_error(t);
        Ok(())
    }

    fn create_binding(&mut self, t: &mut Value, dir: &Value, raw: &str) -> Result<(), String> {
        let title = text(&t["name"]);
        if title.trim().is_empty() || title.encode_utf16().count() > 120 {
            return Err("Directory, title and clientMsgId required".into());
        }
        let cli = t["cli"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("claude");
        if !cli_switch::SUPPORTED_CHAT_CLIS.contains(&cli) {
            return Err(format!(
                "cli must be {}",
                cli_switch::SUPPORTED_CHAT_CLIS.join(", ")
            ));
        }
        let client = raw
            .encode_utf16()
            .take(160)
            .map(|u| {
                u8::try_from(u)
                    .ok()
                    .filter(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(b))
                    .map(char::from)
                    .unwrap_or('_')
            })
            .collect::<String>();
        let (key, task) = self
            .db
            .reserve_schedule_task(&dir["id"], &client, title.trim(), cli)?;
        let sid = text(&task["sessionId"]);
        let id = text(&task["id"]);
        let record = if let Some(r) = self.records.iter().find(|r| r["id"] == sid) {
            if r["dirId"] != dir["id"] || r["taskBoundTaskId"] != id {
                return Err("execution_identity_conflict".into());
            }
            r.clone()
        } else {
            let at = session_records::iso_timestamp_now();
            let p = Path::new(text(&dir["path"]))
                .join(".multicc-worktrees")
                .join(sid);
            let provider = if let Some(pool) =
                multicc_core::provider_registry::app_type_for_cli(cli)
            {
                let defaults = multicc_core::provider_defaults_store::ProviderDefaultsStore::open(
                    self.root.join("provider-defaults.json"),
                );
                defaults.assert_readable()?;
                multicc_core::provider_catalog::normalize_default(
                    self.root,
                    self.home,
                    pool,
                    &js::to_serde(&defaults.get(pool)),
                )?
            } else {
                Value::Null
            };
            let mut r = json!({"id":sid,"dirId":dir["id"],"cli":cli,"kind":"chat","cliSessionId":null,"label":title.trim(),"model":null,"effort":null,"agent":null,"provider":provider,"providerSelection":null,"autoCommit":true,"streaming":true,"autoContinue":true,"createdAt":at,"workspaceState":"planned","workspaceBaseCommit":null,"lastWorkAt":at,"worktreePath":p,"workspaceOwnerSessionId":null,"branch":format!("multicc/{sid}"),"taskBoundTaskId":id});
            r["cliStates"][cli] = cli_switch::active_state(
                &r,
                &json!(chrono::Utc::now().timestamp_millis()),
                multicc_core::cli_capability::is_providerless(cli),
                &[],
            )?;
            let session_key = sid.into();
            self.owner.mutate("cron_bind", |tables| {
                if tables.directories.get(&text(&dir["id"]).into()).is_none() {
                    return Err("目标目录不存在".into());
                }
                if tables.sessions.get(&session_key).is_some() {
                    return Err("execution_identity_conflict".into());
                }
                tables.sessions.insert(js::from_serde(&r))?;
                Ok(())
            })?;
            self.records.push(r.clone());
            r
        };
        crate::ws_chat_native::first_tasks::index_manual_title(
            &self.root.join("task_board.json"),
            &mut self.board,
            &task,
        )?;
        self.db.complete_schedule_task(&key, &record, dir)?;
        t["taskId"] = json!(id);
        t["taskSessionId"] = json!(sid);
        Ok(())
    }

    fn clear_binding_error(t: &mut Value) {
        t["taskBindingVersion"] = 1.into();
        t["taskBindingError"] = json!("");
        t["taskBindingBrokenAt"] = Value::Null;
        t["taskBindingNotifiedFor"] = Value::Null;
    }
}
#[allow(clippy::too_many_arguments)]
// mirror of the retired Node loader signature
fn load(
    root: &Path,
    package: &Path,
    home: &Path,
    owner: &SessionRecords,
    read: Read,
    param: &str,
    body: &Value,
    delete: bool,
) -> Result<(u16, js::JsValue), String> {
    let path = root.join("scheduled_tasks.json");
    let source = store_path(root, package);
    let raw = match std::fs::read(&source) {
        Ok(bytes) => serde_json::from_slice::<Value>(&bytes)
            .ok()
            .filter(Value::is_array)
            .ok_or("invalid schedule store")?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Value::Null,
        Err(e) => return Err(e.to_string()),
    };
    let mut tasks = raw.as_array().cloned().unwrap_or_default();
    if read == Read::Runs {
        if source != path {
            state_file::write_json_atomic(&path, &json!(tasks)).map_err(|e| e.to_string())?;
        }
        return history(&tasks, param);
    }
    let dirs: Vec<Value> =
        owner.read(|tables| tables.directories.values().map(js::to_serde).collect())?;
    if read == Read::Rebind {
        let Some(rule) = tasks.iter_mut().find(|t| t["id"] == param) else {
            return Ok((404, js::from_serde(&json!({"error":"task not found"}))));
        };
        if rule["kind"] == "script" {
            return Ok((
                409,
                js::from_serde(&json!({"error":"脚本任务没有固定 Air 任务，无需重新绑定"})),
            ));
        }
        let previous = rule["taskId"].clone();
        let mut bindings = Bindings::open(root, home, owner)?;
        let summary = bindings.summary(text(&previous))?;
        // Same verdict as `bind`: a deleted target must be rebindable.
        let healthy = !summary.is_null()
            && !target_gone(&bindings.board, text(&previous), &summary)
            && summary["readOnly"] != true;
        if body["force"] != true && healthy {
            return Ok((
                409,
                js::from_serde(&json!({"error":"binding_healthy","taskId":previous})),
            ));
        }
        let Some(dir) = dirs.iter().find(|d| d["id"] == rule["dirId"]) else {
            return Ok((
                409,
                js::from_serde(&json!({"error":"target_directory_not_found","taskId":previous})),
            ));
        };
        let key = format!(
            "cron-rebind:{param}:{}",
            previous.as_str().unwrap_or("unbound")
        );
        bindings.create_binding(rule, dir, &key)?;
        Bindings::clear_binding_error(rule);
        rule["lastSessionId"] = rule["taskSessionId"].clone();
        let reason = fallback(&body["reason"], json!("manual"));
        let mut history = rule["taskRebindHistory"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        history.push(json!({"from":previous,"to":rule["taskId"],"at":chrono::Utc::now().timestamp_millis(),"reason":reason}));
        history.drain(..history.len().saturating_sub(10));
        rule["taskRebindHistory"] = json!(history);
        let summary = bindings.summary(text(&rule["taskId"]))?;
        let rendered = view(
            rule,
            Some(dir),
            &summary,
            chrono::Utc::now().timestamp_millis(),
        )?;
        let mut answer = js::from_serde(
            &json!({"ok":true,"taskId":rule["taskId"],"sessionId":rule["taskSessionId"],"previousTaskId":previous}),
        );
        multicc_core::quota_guard::set(&mut answer, "task", rendered);
        state_file::write_json_atomic(&path, &json!(tasks)).map_err(|e| e.to_string())?;
        return Ok((200, answer));
    }
    if read == Read::Modify {
        let Some(idx) = tasks.iter().position(|t| t["id"] == param) else {
            return Ok((404, js::from_serde(&json!({"error":"task not found"}))));
        };
        let current = &tasks[idx];
        if delete {
            tasks.remove(idx);
            state_file::write_json_atomic(&path, &json!(tasks)).map_err(|e| e.to_string())?;
            return Ok((200, js::from_serde(&json!({"ok":true}))));
        }
        for (field, error) in [
            ("dirId", "固定任务的工作目录不能修改；请新建另一条定时任务"),
            ("cli", "请打开固定 Air 任务修改 CLI / Provider"),
        ] {
            if truthy(&current["taskId"]) && body.get(field).is_some_and(|v| v != &current[field]) {
                return Ok((409, js::from_serde(&json!({"error":error}))));
            }
        }
        let mut merged = current.clone();
        for key in [
            "kind",
            "command",
            "scriptTimeoutMs",
            "name",
            "dirId",
            "cli",
            "prompt",
            "cron",
            "enabled",
            "createdBy",
            "dirPath",
        ] {
            if let Some(v) = body.get(key) {
                merged[key] = v.clone();
            }
        }
        let patch = match super::cron_create::definition(&merged, &dirs, package) {
            Ok(v) => v,
            Err(e) => return Ok((400, js::from_serde(&json!({"error":e})))),
        };
        let t = &mut tasks[idx];
        for (k, v) in patch.as_object().ok_or("invalid schedule")? {
            t[k] = v.clone();
        }
        t["_tickKey"] = Value::Null;
        let dir = dirs.iter().find(|d| d["id"] == t["dirId"]);
        let summary = if let Some(id) = t["taskId"].as_str() {
            Bindings::open(root, home, owner)?.summary(id)?
        } else {
            Value::Null
        };
        let v = view(t, dir, &summary, chrono::Utc::now().timestamp_millis())?;
        state_file::write_json_atomic(&path, &json!(tasks)).map_err(|e| e.to_string())?;
        return Ok((200, v));
    }
    if read == Read::Create {
        let mut task = match super::cron_create::definition(body, &dirs, package) {
            Ok(task) => task,
            Err(error) => return Ok((400, js::from_serde(&json!({"error":error})))),
        };
        if let Some(name) = task["name"].as_str() {
            task["name"] = super::cron_create::with_default_title_icon(name).into();
        }
        let dir = dirs.iter().find(|dir| dir["id"] == task["dirId"]);
        let mut summary = Value::Null;
        // A failed bind or final write leaves a private reservation. Retrying
        // this definition reuses its SQLite clientMsgId without making an
        // incomplete rule visible to the scheduler.
        let pending = super::cron_create::reserve(root, &mut task)?;
        if let Some(committed) = tasks.iter().find(|t| t["id"] == task["id"]) {
            task = committed.clone();
        } else {
            if task["kind"] != "script" {
                Bindings::open(root, home, owner)?.bind(&mut task, dir)?;
            }
            tasks.push(task.clone());
            state_file::write_json_atomic(&path, &json!(tasks)).map_err(|e| e.to_string())?;
        }
        if let Some(id) = task["taskId"].as_str() {
            summary = Bindings::open(root, home, owner)?.summary(id)?;
        }
        std::fs::remove_file(pending).map_err(|e| e.to_string())?;
        return Ok((
            200,
            view(&task, dir, &summary, chrono::Utc::now().timestamp_millis())?,
        ));
    }
    let mut binding = None;
    let mut rows = vec![];
    let now = chrono::Utc::now().timestamp_millis();
    for t in &mut tasks {
        if t.is_null() {
            return Err("invalid schedule".into());
        }
        let dir = dirs.iter().find(|d| d["id"] == t["dirId"]);
        let mut summary = Value::Null;
        if t["kind"] != "script" && t.is_object() {
            if binding.is_none() {
                binding = Some(Bindings::open(root, home, owner)?);
            }
            let b = binding.as_mut().unwrap();
            if let Err(error) = b.bind(t, dir) {
                t["taskBindingError"] = error.into();
                t["taskBindingBrokenAt"] = fallback(&t["taskBindingBrokenAt"], now.into());
                t["taskBindingNotifiedFor"] = fallback(&t["taskId"], json!("unbound"));
            }
            if read == Read::List {
                if let Some(id) = t["taskId"].as_str() {
                    summary = b.summary(id)?;
                }
            }
        }
        if read == Read::List {
            rows.push(view(t, dir, &summary, now)?);
        }
    }
    if raw.as_array() != Some(&tasks) || source != path {
        state_file::write_json_atomic(&path, &json!(tasks)).map_err(|e| e.to_string())?;
    }
    if read == Read::Calendar {
        let (status, body) = super::cron_calendar::render(&tasks, param, now);
        Ok((status, js::from_serde(&body)))
    } else {
        Ok((200, js::JsValue::Array(rows)))
    }
}
pub(crate) async fn handle(
    app: &Arc<App>,
    owner: &Arc<SessionRecords>,
    ctx: &RequestCtx,
    read: Read,
    body: Value,
) -> Response<Body> {
    use multicc_core::http_gate::{query_string, query_value};
    let param = match read {
        Read::Create | Read::List => String::new(),
        Read::Calendar => query_string(&query_value(&ctx.original_url, "month")),
        Read::Modify => {
            let raw = ctx
                .path
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .unwrap_or_default();
            let Some(id) = super::download::decode_uri_component(raw) else {
                return express::error(ctx, 400, "Failed to decode param");
            };
            id
        }
        Read::Runs | Read::Run | Read::Rebind => {
            let raw = ctx
                .path
                .trim_end_matches('/')
                .rsplit('/')
                .nth(1)
                .unwrap_or_default();
            let Some(id) = super::download::decode_uri_component(raw) else {
                return express::error(ctx, 400, "Failed to decode param");
            };
            id
        }
    };
    if ctx.method == "OPTIONS" {
        return super::options(
            ctx,
            match read {
                Read::Create | Read::List => "GET,HEAD,POST",
                Read::Calendar => "PATCH,DELETE,GET,HEAD",
                Read::Runs => "GET,HEAD",
                Read::Run | Read::Rebind => "POST",
                Read::Modify => "PATCH,DELETE",
            },
        );
    }
    if read == Read::Run {
        return match super::cron_runtime::manual(app, owner, param).await {
            Ok((status, body)) => express::json(ctx, status, &body, &[]),
            Err(_) => express::error(ctx, 500, "schedule storage unavailable"),
        };
    }
    let app_after = app.clone();
    let app = app.clone();
    let owner = owner.clone();
    let delete = ctx.method == "DELETE";
    let result = tokio::spawn(async move {
        let execution = if matches!(read, Read::Modify | Read::Rebind) {
            Some(app.cron_execution.for_rule(&param).await)
        } else {
            None
        };
        let _execution = if let Some(execution) = &execution {
            if delete {
                execution.cancelled.send_replace(());
            }
            Some(execution.lock.lock().await)
        } else {
            None
        };
        let _cron = app.cron_lock.lock().await;
        let _tasks = app.task_shell_write.lock().await;
        let root = app.data_root.clone();
        let package = app.package_root.clone();
        let home = app.home_dir.clone();
        tokio::task::spawn_blocking(move || {
            let (status, body) = load(&root, &package, &home, &owner, read, &param, &body, delete)?;
            js::json_stringify(&body)
                .map(|s| (status, s))
                .ok_or_else(|| String::from("invalid schedule response"))
        })
        .await
    })
    .await;
    match result {
        Ok(Ok(Ok((status, body)))) => {
            if status == 200 && matches!(read, Read::Create | Read::Rebind | Read::Modify) {
                tokio::spawn(async move {
                    let _ = super::air_routes::native::refresh_after_write(&app_after).await;
                });
            }
            express::send(
                ctx,
                status,
                "application/json; charset=utf-8",
                body.into_bytes(),
                &[],
            )
        }
        _ => express::error(ctx, 500, "schedule read unavailable"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(kind: &str, last_run_at: i64, status: &str) -> Value {
        json!({
            "id":"cron_1","name":"Hourly","dirId":"dir_1","kind":kind,"cron":"0 * * * *",
            "enabled":true,"taskId":"tsk_1","lastRunAt":last_run_at,"lastStatus":status,
            "lastError":"","runs":[{"at":last_run_at,"reason":"schedule","status":status,"error":""}]
        })
    }

    fn task(state: &str, at: i64, error: Option<&str>) -> Value {
        json!({"status":"active","readOnly":false,"runtime":{},
            "runState":state,"runStateAt":at,"runError":error})
    }

    fn render(t: &Value, s: &Value) -> Value {
        let dir = json!({"name":"marketing"});
        js::to_serde(&view(t, Some(&dir), s, 0).unwrap())
    }

    #[test]
    fn a_pinned_task_that_was_deleted_or_lost_its_session_is_a_broken_binding() {
        let board = json!({"tasks":{},"deletedTaskIds":["tsk_gone","tsk_other"]});
        let live = json!({"id":"tsk_live","sessionId":"sess_1","status":"active","readOnly":false});
        // Healthy: not deleted and it still has an execution session.
        assert!(!target_gone(&board, "tsk_live", &live));
        // Deleted from the board even though the task-shell rows remain.
        assert!(target_gone(&board, "tsk_gone", &live));
        // The session record is gone (the summary resolves no session id).
        let orphan = json!({"id":"tsk_live","sessionId":null,"status":"active","readOnly":false});
        assert!(target_gone(&board, "tsk_live", &orphan));
        // A board without the tombstone list is not treated as "deleted".
        assert!(!target_gone(&json!({"tasks":{}}), "tsk_live", &live));
    }

    #[test]
    fn a_turn_that_failed_after_the_fire_is_not_reported_as_accepted() {
        let out = render(
            &rule("agent", 1_000, "ok"),
            &task("error", 2_000, Some("upstream refused")),
        );
        assert_eq!(out["lastStatus"], "error");
        assert_eq!(out["lastError"], "目标任务本次执行失败：upstream refused");
        assert_eq!(out["recentRuns"][0]["status"], "error");
        assert_eq!(out["recentRuns"][0]["error"], out["lastError"]);

        // A queued receipt is overridden the same way once its turn failed.
        let queued = render(&rule("agent", 1_000, "queued"), &task("error", 1_000, None));
        assert_eq!(queued["lastStatus"], "error");
        assert_eq!(queued["lastError"], "目标任务本次执行失败");
    }

    #[test]
    fn the_stored_status_stands_when_the_failure_is_not_this_fires() {
        // The error belongs to an earlier turn than the fire.
        let stale = render(
            &rule("agent", 2_000, "ok"),
            &task("error", 1_000, Some("old")),
        );
        assert_eq!(stale["lastStatus"], "ok");
        assert_eq!(stale["lastError"], "");
        assert_eq!(stale["recentRuns"][0]["status"], "ok");
        // Other states and unknown task state keep the receipt.
        for state in ["succeeded", "running", "waiting", "idle"] {
            let out = render(&rule("agent", 1_000, "ok"), &task(state, 2_000, None));
            assert_eq!(out["lastStatus"], "ok", "{state}");
        }
        let unknown = render(&rule("agent", 1_000, "ok"), &json!({"runtime":{}}));
        assert_eq!(unknown["lastStatus"], "ok");
        // A script reports its own exit code, and an error receipt is kept as is.
        let script = render(
            &rule("script", 1_000, "ok"),
            &task("error", 2_000, Some("x")),
        );
        assert_eq!(script["lastStatus"], "ok");
        let receipt = render(
            &rule("agent", 1_000, "error"),
            &task("error", 2_000, Some("x")),
        );
        assert_eq!(receipt["lastError"], "");
    }

    #[test]
    fn default_alarm_icon_applies_on_create_without_duplication_and_respects_modify() {
        assert_eq!(
            super::super::cron_create::with_default_title_icon("每日早报"),
            "⏰ 每日早报"
        );
        assert_eq!(
            super::super::cron_create::with_default_title_icon("⏰ 每日早报"),
            "⏰ 每日早报"
        );
        assert_eq!(
            super::super::cron_create::with_default_title_icon("  ⏰巡检  "),
            "⏰巡检"
        );

        let dir = std::env::temp_dir().join(format!(
            "multicc-cron-alarm-test-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let root = dir.join("data");
        let work = dir.join("work");
        let home = dir.join("home");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(&home).unwrap();

        let owner = SessionRecords::open(&root).unwrap();
        owner
            .mutate("seed-dir", |tables| {
                tables.directories.insert(js::from_serde(&json!({
                    "id": "dir_1",
                    "name": "repo",
                    "path": work.to_string_lossy(),
                })))?;
                Ok(())
            })
            .unwrap();

        // Create an agent schedule -> auto-prefixes `⏰ ` and binds fixed task with manual titleSource.
        let (status, created) = load(
            &root,
            &dir,
            &home,
            &owner,
            Read::Create,
            "",
            &json!({
                "name": "每日汇总",
                "dirId": "dir_1",
                "cli": "claude",
                "prompt": "汇报昨日数据",
                "cron": "0 9 * * *",
                "enabled": true
            }),
            false,
        )
        .unwrap();
        assert_eq!(status, 200);
        let created = js::to_serde(&created);
        assert_eq!(created["name"], "⏰ 每日汇总");
        assert_eq!(created["taskTitle"], "⏰ 每日汇总");
        let task_id = created["taskId"].as_str().unwrap();
        let board: Value =
            serde_json::from_slice(&std::fs::read(root.join("task_board.json")).unwrap()).unwrap();
        assert_eq!(board["tasks"][task_id]["title"], "⏰ 每日汇总");
        assert_eq!(board["tasks"][task_id]["titleSource"], "manual");

        // Creating a script schedule whose title already starts with `⏰` does not duplicate it.
        let (status_script, created_script) = load(
            &root,
            &dir,
            &home,
            &owner,
            Read::Create,
            "",
            &json!({
                "kind": "script",
                "name": "⏰ 健康检查",
                "dirId": "dir_1",
                "command": "echo ok",
                "cron": "*/10 * * * *",
                "enabled": true
            }),
            false,
        )
        .unwrap();
        assert_eq!(status_script, 200);
        let created_script = js::to_serde(&created_script);
        assert_eq!(created_script["name"], "⏰ 健康检查");

        // Modifying the schedule respects explicit user title edits (can remove `⏰`).
        let cron_id = created["id"].as_str().unwrap();
        let (status_mod, modified) = load(
            &root,
            &dir,
            &home,
            &owner,
            Read::Modify,
            cron_id,
            &json!({"name": "纯文本标题"}),
            false,
        )
        .unwrap();
        assert_eq!(status_mod, 200);
        assert_eq!(js::to_serde(&modified)["name"], "纯文本标题");

        let _ = std::fs::remove_dir_all(&dir);
    }
}

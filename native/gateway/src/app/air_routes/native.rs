use super::super::{task_routes::native as shared, App};

mod creation;
mod employee;
mod evidence;
mod fast_open;
mod relocation;
mod sources;
pub(crate) mod topics;
pub(crate) mod workspace;
use multicc_core::{
    chat_history_index_db::LastMessageTsCache,
    durable_state,
    js::{self, string::js_trim},
    random_id::random_uuid_v4,
    task_domain::{air, board, cards, js_string, num, text, truth},
    task_read_model::ReadModel,
    task_state_reconcile,
    task_store::TaskStore,
};
pub(crate) use relocation::relocate_task;
use serde_json::{json, Map, Value};
use std::{
    collections::HashSet,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
use tokio::sync::watch;

#[derive(Default)]
pub(crate) struct Index {
    model: ReadModel,
    opened: bool,
    checked_at: Option<i64>,
    cheap: Option<sources::CheapStamp>,
    merge_generation: u64,
    task_store: Option<sources::ResidentStore>,
    transcript_ts_cache: LastMessageTsCache,
    run_state_deadline: Option<f64>,
    issue: Option<Value>,
    publication: Option<watch::Sender<()>>,
}

const _: fn() = || {
    fn require<T: Default + Send>() {}
    require::<Index>();
};

#[derive(Debug)]
pub(super) struct Failure {
    pub status: u16,
    pub code: String,
    pub message: String,
}

impl Failure {
    fn new(status: u16, code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            status,
            code: code.into(),
            message: message.into(),
        }
    }
}

impl From<String> for Failure {
    fn from(error: String) -> Self {
        eprintln!("[multicc/air] {error}");
        Self::new(500, "air_request_failed", "Request failed")
    }
}

impl From<crate::app::directory_list::WorkspaceError> for Failure {
    fn from(error: crate::app::directory_list::WorkspaceError) -> Self {
        eprintln!("[multicc/air] {}: {}", error.code, error.detail);
        Self::new(error.status, error.code, error.message)
    }
}

type Result<T> = std::result::Result<T, Failure>;

struct Inputs {
    board: Value,
    shell: Vec<Value>,
    records: Map<String, Value>,
    directories: Vec<Value>,
    provider_names: Arc<std::collections::HashMap<String, String>>,
    agy_accounts: Arc<multicc_core::agy_accounts::AgyAccountNameIndex>,
    history_root: std::path::PathBuf,
}

impl Inputs {
    fn load(app: &App, store: &mut TaskStore) -> Result<Self> {
        let (sessions, directories) = shared::records(app)?;
        let mut inputs = Self::from_snapshot(
            &app.data_root,
            shared::read_board(&app.data_root)?,
            sessions,
            directories,
            store,
        )?;
        inputs.provider_names = crate::ws_chat_native::provider::provider_names_with_home(
            &app.data_root,
            &app.home_dir,
        );
        inputs.agy_accounts = Arc::new(multicc_core::agy_accounts::AgyAccountNameIndex::load(
            &multicc_core::agy_accounts::effective_home(&app.home_dir),
        ));
        Ok(inputs)
    }

    fn from_snapshot(
        root: &Path,
        board: Value,
        mut sessions: Vec<Value>,
        directories: Vec<Value>,
        store: &mut TaskStore,
    ) -> Result<Self> {
        shared::reconcile_records_with_orchestration(root, &mut sessions);
        let records = sessions
            .into_iter()
            .filter_map(|record| {
                let id = record["id"].as_str()?.to_owned();
                Some((id, record))
            })
            .collect();
        let mut shell = shared::store_call(store, json!({"op":"list","kind":"task"}))?;
        Ok(Self {
            board,
            shell: shell.as_array_mut().map(std::mem::take).unwrap_or_default(),
            records,
            directories,
            provider_names: crate::ws_chat_native::provider::provider_names(root),
            agy_accounts: Arc::new(multicc_core::agy_accounts::AgyAccountNameIndex::default()),
            history_root: root.join("chat_history"),
        })
    }

    fn agy_account_name(&self, record: &Value) -> Value {
        let cli = text(&record["cli"]);
        let pending_cli = text(&record["pendingConfiguration"]["cli"]);
        let pinned = record["cliAccounts"]["agy"]
            .as_str()
            .map(str::trim)
            .filter(|id| !id.is_empty());
        if cli != "agy" && pending_cli != "agy" && pinned.is_none() {
            return Value::Null;
        }
        self.agy_accounts
            .resolve(pinned)
            .map(|name| json!(name))
            .unwrap_or(Value::Null)
    }

    fn provider_name(&self, record: &Value) -> Value {
        let raw_id = text(&record["provider"]);
        if let Some(name) = record["providerName"]
            .as_str()
            .filter(|name| !name.is_empty() && *name != raw_id)
        {
            return json!(name);
        }
        if !raw_id.is_empty() {
            if let Some(line) = multicc_core::provider_registry::NativeProviderLine::parse(raw_id) {
                return json!(line.name());
            }
            if let Some(name) = self.provider_names.get(raw_id) {
                return json!(name);
            }
        }
        first(&record["providerName"], &record["provider"]).clone()
    }

    fn record(&self, session: &Value) -> &Value {
        self.records.get(text(session)).unwrap_or(&Value::Null)
    }

    fn dir(&self, task: &Value, record: &Value) -> Value {
        let id = board::dir(&self.board, task);
        if id.is_null() {
            record["dirId"].clone()
        } else {
            id
        }
    }
}

fn event_session(task: &Value) -> &Value {
    [
        &task["routing"]["workerSessionId"],
        &task["chatSessionId"],
        &task["sessionId"],
    ]
    .into_iter()
    .find(|id| truth(id))
    .unwrap_or(&Value::Null)
}

fn session_id(task: &Value) -> &Value {
    [&task["chatSessionId"], &task["sessionId"]]
        .into_iter()
        .find(|id| truth(id))
        .unwrap_or(&Value::Null)
}

fn session_run_state(record: &Value) -> &Value {
    record
        .get("runState")
        .filter(|v| truth(v))
        .unwrap_or(&record["taskState"]["runState"])
}

fn run_facts(records: &Map<String, Value>) -> Value {
    Value::Object(
        records
            .iter()
            .map(|(id, record)| {
                let (reconciled_state, run_state_at) =
                    task_state_reconcile::reconciled_run_state_fact(
                        &record["taskState"],
                        record["runState"].as_str(),
                    );
                let run_state = reconciled_state
                    .map(Value::String)
                    .unwrap_or_else(|| session_run_state(record).clone());
                let mut entry = Map::with_capacity(3);
                entry.insert("runState".to_owned(), run_state);
                if let Some(at) = run_state_at {
                    entry.insert("runStateAt".to_owned(), json!(at));
                }
                entry.insert("taskState".to_owned(), record["taskState"].clone());
                (id.clone(), Value::Object(entry))
            })
            .collect(),
    )
}

fn directory_rows(inputs: &Inputs, info: &Value) -> Vec<Value> {
    inputs.directories.iter().filter_map(|dir| {
        let id = dir["id"].as_str()?;
        let life = &info["lifecycle"][id];
        Some(json!({
            "id":id,"name":dir["name"],"path":dir["path"],
            "worktreeCount":num(&info["worktreeCounts"][id]),
            "worktreeLifecycle":if life.is_null() {
                json!({"resident":0,"retained":0,"hibernated":0,"planned":0,"leased":0,"onDisk":0,"total":0})
            } else {life.clone()},
        }))
    }).collect()
}

fn records_map(inputs: &Inputs) -> Value {
    Value::Object(inputs.records.clone())
}

fn access_record_projection(record: &Value) -> Value {
    let mut out = Map::with_capacity(4);
    for key in ["kind", "taskExecutionSlot", "experimentalMode", "type"] {
        if let Some(value) = record.get(key) {
            out.insert(key.to_owned(), value.clone());
        }
    }
    Value::Object(out)
}

fn access_records_map(records: &Map<String, Value>) -> Value {
    Value::Object(
        records
            .iter()
            .map(|(id, record)| (id.clone(), access_record_projection(record)))
            .collect(),
    )
}

fn task_access_records(task: &Value, records: &Map<String, Value>) -> Value {
    let mut subset = Map::new();
    let mut add = |id: &str| {
        if !id.is_empty() && !subset.contains_key(id) {
            if let Some(record) = records.get(id) {
                subset.insert(id.to_owned(), access_record_projection(record));
            }
        }
    };
    add(text(&task["sessionId"]));
    add(text(&task["chatSessionId"]));
    if let Some(refs) = task["refs"].as_array() {
        for r in refs {
            add(text(&r["sessionId"]));
        }
    }
    Value::Object(subset)
}

fn task_access(
    store: &mut TaskStore,
    task: &Value,
    lifecycle: &Value,
    records: &Map<String, Value>,
) -> Result<Value> {
    let subset = task_access_records(task, records);
    let owner = shared::store_call(
        store,
        json!({
            "op":"rule","action":"ownerPlan","task":task,"records":subset,"taskFirst":true,
        }),
    )?;
    let shell = if let Some(id) = owner["shellId"].as_str() {
        store.shell_record(id)?
    } else {
        Value::Null
    };
    Ok(shared::store_call(
        store,
        json!({
            "op":"rule","action":"taskAccess","task":task,"owner":shell,"lifecycle":lifecycle,
        }),
    )?)
}

fn first<'a>(left: &'a Value, right: &'a Value) -> &'a Value {
    if truth(left) {
        left
    } else {
        right
    }
}

fn runtime(record: &Value, open: bool, provider_name: Value, agy_account_name: Value) -> Value {
    let chosen_model = if record["providerSelection"]["mode"] == "auto" {
        first(&record["autoProviderLastRoute"]["model"], &record["model"])
    } else {
        &record["model"]
    };
    let mut config = json!({
        "cli":record["cli"],"model":record["model"],"effectiveModel":chosen_model,
        "claudeWorkflow":record["claudeWorkflow"],"preferSubtasks":record["preferSubtasks"],
        "effort":record["effort"],"provider":record["provider"],
        "providerName":provider_name,
        "providerSelection":record["providerSelection"],
        "cliAccounts":record["cliAccounts"],
        "agyAccountName":agy_account_name,
        "subagent":record["subagent"],"pendingConfiguration":record["pendingConfiguration"],
        // 一次性升/降档提示：让胶囊按钮在下一轮重判前保持高亮，重判后被服务端清掉。
        "smartTierNudge":record["smartTierNudge"],
    });
    if !open {
        config["effectiveEffort"] = record["effort"].clone();
        config["rolePresetId"] = record["rolePresetId"].clone();
    }
    config
}

fn millis(value: &Value) -> Value {
    value
        .as_i64()
        .map(|at| json!(at))
        .or_else(|| {
            chrono::DateTime::parse_from_rfc3339(text(value))
                .ok()
                .map(|date| json!(date.timestamp_millis()))
        })
        .unwrap_or(Value::Null)
}

fn admission(store: &mut TaskStore) -> Result<Value> {
    Ok(json!({
        "workspaces":shared::store_call(store,json!({"op":"list","kind":"workspace:record"}))?,
        "leases":shared::store_call(store,json!({"op":"list","kind":"workspace:lease"}))?,
    }))
}

fn resource(
    task: &Value,
    record: &Value,
    lifecycle: &Value,
    dir: &Value,
    access: &Value,
    admission: &Value,
    provider_name: Value,
) -> Value {
    let sid = first(&record["workspaceOwnerSessionId"], session_id(task));
    let workspace = admission["workspaces"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|w| !w["ownerId"].is_null() && w["ownerId"] == *sid)
        .unwrap_or(&Value::Null);
    let lease = admission["leases"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|l| !l["workspaceId"].is_null() && l["workspaceId"] == workspace["id"])
        .unwrap_or(&Value::Null);
    card_base(
        lifecycle,
        record,
        dir,
        access,
        workspace,
        lease,
        provider_name,
        None,
    )
}

fn collect_task_sessions(task: &Value, entry: &Value) -> Vec<String> {
    let mut ids = Vec::new();
    let mut push = |value: &Value| {
        if let Some(id) = value.as_str() {
            if !id.is_empty() && !ids.iter().any(|seen| seen == id) {
                ids.push(id.to_owned());
            }
        }
    };
    push(&task["chatSessionId"]);
    push(&task["sessionId"]);
    push(&task["routing"]["workerSessionId"]);
    push(&entry["sessionId"]);
    if let Some(history) = entry["historySessionIds"].as_array() {
        for sid in history {
            push(sid);
        }
    }
    if let Some(refs) = task["refs"].as_array() {
        for r in refs {
            push(&r["sessionId"]);
        }
    }
    ids
}

#[allow(clippy::too_many_arguments)]
fn card_base(
    lifecycle: &Value,
    record: &Value,
    dir: &Value,
    access: &Value,
    workspace: &Value,
    lease: &Value,
    provider_name: Value,
    persisted_last_message_at: Option<f64>,
) -> Value {
    let mut payload = json!({
        "task":lifecycle,"record":record,"dirId":dir,"access":access,
        "workspace":workspace,"lease":lease,
        "providerName":provider_name,
    });
    if let Some(at) = persisted_last_message_at.filter(|ts| ts.is_finite() && *ts > 0.0) {
        payload["lastMessageAt"] = json!(at);
    }
    cards::base(&payload)["card"].clone()
}

fn default_smart_runtime(data_root: &Path, home_dir: &Path, inputs: &Inputs) -> Option<Value> {
    let selection = crate::app::run_config_presets::build_default_smart_selection(
        data_root, home_dir, "claude",
    )?;
    let primary = selection["candidates"].as_array()?.first()?;
    let cli = multicc_core::cli_capability::name_of(primary["cli"].as_str().unwrap_or("claude"));
    let provider = primary["providerId"]
        .as_str()
        .filter(|id| !id.is_empty())
        .map(str::to_owned);
    let provider_name = provider
        .as_deref()
        .map(|id| inputs.provider_name(&json!({ "provider": id })))
        .unwrap_or(Value::Null);
    let agy_account_name = if cli == "agy" {
        inputs.agy_account_name(&json!({ "cli": cli }))
    } else {
        Value::Null
    };
    Some(json!({
        "cli": cli,
        "provider": provider,
        "providerName": provider_name,
        "providerSelection": selection,
        "model": Value::Null,
        "claudeWorkflow": Value::Null,
        "preferSubtasks": Value::Null,
        "effort": Value::Null,
        "subagent": Value::Null,
        "cliAccounts": Value::Null,
        "agyAccountName": agy_account_name,
    }))
}

fn worktree_session_record<'a>(inputs: &'a Inputs, task: &Value) -> &'a Value {
    let primary = inputs.record(session_id(task));
    let candidate = if primary.is_object()
        && (!text(&primary["worktreePath"]).is_empty()
            || !text(&primary["workspaceOwnerSessionId"]).is_empty())
    {
        primary
    } else {
        let ev = inputs.record(event_session(task));
        if ev.is_object() {
            ev
        } else {
            primary
        }
    };
    let owner = text(&candidate["workspaceOwnerSessionId"]);
    if !owner.is_empty() {
        let resolved = inputs.record(&json!(owner));
        if resolved.is_object() {
            return resolved;
        }
    }
    candidate
}

#[allow(clippy::too_many_arguments)]
fn project(
    history_root: &Path,
    ts_cache: &mut LastMessageTsCache,
    store: &mut TaskStore,
    inputs: &Inputs,
    lists: &sources::AirLists,
    schedules: &std::collections::HashMap<String, crate::app::cron_list::TaskScheduleMeta>,
    merge_cache: Option<&Arc<crate::app::session_merge::Cache>>,
    default_runtime: Option<Value>,
    live_terminals: &std::collections::BTreeMap<String, Option<u64>>,
    at: f64,
) -> Result<(Value, Option<f64>)> {
    let dir_by_id: std::collections::HashMap<&str, &Value> = inputs
        .directories
        .iter()
        .filter_map(|dir| dir["id"].as_str().map(|id| (id, dir)))
        .collect();
    let records = records_map(inputs);
    let facts = run_facts(&inputs.records);
    let admission = admission(store)?;
    let info = air::projection_inputs(
        &inputs.board,
        &json!({
            "records":records,"admission":admission,"shellTasks":inputs.shell,"resourceIndex":true,
        }),
    );
    let mut tasks = Vec::new();
    let mut entries: std::collections::HashMap<_, _> = inputs
        .shell
        .iter()
        .filter_map(|task| task["id"].as_str().map(|id| (id, task)))
        .collect();
    let visible = info["tasks"].as_array().map_or(&[][..], Vec::as_slice);
    let candidates = visible
        .iter()
        .map(|task| {
            let mut entry = entries.remove(text(&task["id"])).unwrap_or(task).clone();
            if entry["origin"].is_null() {
                entry["origin"] = task
                    .get("origin")
                    .cloned()
                    .unwrap_or_else(|| multicc_core::task_domain::normalize::origin(&task["id"]));
            }
            (task, entry)
        })
        .collect::<Vec<_>>();
    let items = candidates
        .iter()
        .map(|(task, entry)| json!({"task":entry,"lifecycle":task}))
        .collect::<Vec<_>>();
    let access_records = access_records_map(&inputs.records);
    let accesses =
        store.air_access(&json!({"records":access_records,"taskFirst":true,"items":items}))?;
    let accesses: Value =
        multicc_core::json_lenient::from_str(&accesses).map_err(|err| err.to_string())?;
    let mut index_db = None;
    let mut seen_sessions = HashSet::new();
    for (i, (task, entry)) in candidates.iter().enumerate() {
        let id = text(&task["id"]);
        let record = inputs.record(session_id(task));
        let access = if accesses[i].is_object() && accesses[i]["pending"] != true {
            accesses[i].clone()
        } else {
            task_access(store, entry, task, &inputs.records)?
        };
        let resource = &info["resourceIndex"][id];
        let lookup = |kind: &str, index: &Value| {
            index
                .as_u64()
                .and_then(|index| admission[kind].get(index as usize))
                .unwrap_or(&Value::Null)
        };
        let mut persisted_last: f64 = 0.0;
        for sid in collect_task_sessions(task, entry) {
            if let Some(ts) = ts_cache.last_message_ts(history_root, &sid, &mut index_db) {
                persisted_last = persisted_last.max(ts);
            }
            seen_sessions.insert(sid);
        }
        let mut card = card_base(
            task,
            record,
            &info["taskDirs"][id],
            &access,
            lookup("workspaces", &resource[0]),
            lookup("leases", &resource[1]),
            inputs.provider_name(record),
            (persisted_last > 0.0).then_some(persisted_last),
        );
        if !card["updatedAt"].is_number() {
            card["updatedAt"] = millis(&card["updatedAt"]);
        }
        let merge = if let Some(cache) = merge_cache {
            let residency = text(&card["resource"]["residency"]);
            if text(&task["status"]) != "archived"
                && matches!(residency, "resident" | "retained" | "hibernated")
            {
                let ws_record = worktree_session_record(inputs, task);
                if ws_record.is_object()
                    && !text(&ws_record["worktreePath"]).is_empty()
                    && !text(&ws_record["branch"]).is_empty()
                {
                    let dir_id = text(first(&ws_record["dirId"], &card["dirId"]));
                    dir_by_id
                        .get(dir_id)
                        .map(|dir| cache.get(ws_record, dir))
                        .unwrap_or(Value::Null)
                } else {
                    Value::Null
                }
            } else {
                Value::Null
            }
        } else {
            Value::Null
        };
        card = cards::overlay_parts(task, &card, &facts, at, &merge, &Value::Null);
        let unattended = &inputs.record(event_session(task))["unattended"];
        if unattended.is_object() {
            card["unattended"] = json!({
                "status":unattended["status"],"rounds":num(&unattended["rounds"]).floor().max(0.),
                "deadlineAt":unattended["deadlineAt"].as_f64().filter(|at| *at > 0.),
                "evaluating":unattended["evaluating"] == true,
            });
        }
        if let Some(sched) = schedules.get(id) {
            card["scheduled"] = json!(true);
            card["scheduleEnabled"] = json!(sched.enabled);
            card["cronJobId"] = json!(sched.cron_job_id);
        }
        tasks.push(card);
    }
    ts_cache.retain_sessions(&seen_sessions);
    cards::sort(&mut tasks);
    let terminals = inputs
        .records
        .values()
        .filter(|r| r["kind"] == "terminal" && !matches!(text(&r["type"]), "aux" | "gateway"))
        .map(|r| {
            let id = text(&r["id"]);
            let (state, last_activity_at) = match live_terminals.get(id) {
                Some(Some(ts)) => ("running", json!(ts)),
                Some(None) => ("running", Value::Null),
                None => ("stopped", Value::Null),
            };
            json!({
                "id": r["id"],
                "dirId": r["dirId"],
                "label": first(&r["label"], &r["id"]),
                "kind": "terminal",
                "cli": r["cli"],
                "state": state,
                "lastActivityAt": last_activity_at,
                "createdAt": millis(&r["createdAt"]),
            })
        })
        .collect::<Vec<_>>();
    let last = inputs
        .records
        .values()
        .filter(|r| {
            r["kind"] == "chat"
                && r["taskExecutionSlot"] != true
                && !matches!(text(&r["type"]), "aux" | "gateway")
        })
        .max_by_key(|r| text(first(&r["lastWorkAt"], &r["createdAt"])));
    let last = last
        .map(|r| {
            json!({
                "cli":r["cli"],"provider":r["provider"],
                "providerName":inputs.provider_name(r),
                "providerSelection":r["providerSelection"],"model":r["model"],
                "claudeWorkflow":r["claudeWorkflow"],"preferSubtasks":r["preferSubtasks"],
                "effort":r["effort"],"subagent":r["subagent"],
                "cliAccounts":r["cliAccounts"],
                "agyAccountName":inputs.agy_account_name(r),
            })
        })
        .or(default_runtime);
    let known = visible
        .iter()
        .filter_map(|t| t["id"].as_str())
        .collect::<HashSet<_>>();
    let ignores = effective_ignores(&lists.ignores, visible, inputs, &facts, at);
    let next_deadline = visible
        .iter()
        .filter_map(cards::run_state_deadline)
        .filter(|deadline| *deadline >= at)
        .min_by(f64::total_cmp);
    let snapshot = json!({
        "ok":true,
        "directories":directory_rows(inputs,&info),
        "taskPins":normalize_ids(&lists.pins,100,&known),
        "taskTodos":normalize_ids(&lists.todos,500,&known),
        "taskTodoIgnored":ignored_ids(&ignores),
        "clis":multicc_core::cli_switch::SUPPORTED_CHAT_CLIS,
        "migration":shared::store_call(store,json!({"op":"migration"}))?,
        "lastRuntime":last,
        "sessions":terminals,
        "tasks":tasks,
    });
    Ok((snapshot, next_deadline))
}

impl Index {
    fn command(&mut self, command: Value) -> Result<Value> {
        let response = self
            .model
            .run(&json!({"op":"air","command":command}).to_string())?;
        Ok(multicc_core::json_lenient::from_str(&response).map_err(|err| err.to_string())?)
    }

    fn refresh(&mut self, app: &App) -> Result<()> {
        let result = self.rebuild(app);
        let issue = result
            .as_ref()
            .err()
            .filter(|_| self.checked_at.is_some())
            .map(|error| {
                let (code, message) = if multicc_core::air_routes::data_volume_full(&app.data_root)
                {
                    multicc_core::air_routes::DISK_FULL_ISSUE
                } else {
                    (error.code.as_str(), "首页摘要刷新失败，请稍后重试")
                };
                json!({"code":code,"message":message})
            });
        let notify = result.as_ref().is_ok_and(|changed| *changed) || self.issue != issue;
        self.issue = issue;
        if let Some(sender) = self.publication.as_ref().filter(|_| notify) {
            sender.send_replace(());
        }
        result.map(|_| ())
    }

    fn rebuild(&mut self, app: &App) -> Result<bool> {
        // The index guard lives on the blocking thread. A source may change
        // through another route during assembly, so publish only a stable capture.
        // Link resolution can remove a stale index row and rebuild it on the next pass.
        let mut last_projection: Option<(Value, Option<f64>, u64, i64)> = None;
        for _ in 0..3 {
            let store = sources::task_store(app, &mut self.task_store)?;
            let Some(cheap) = sources::CheapStamp::capture(app, store)? else {
                continue;
            };
            let merge_gen = app.session_merge.generation();
            let now = shared::now();
            if self.cheap.as_ref() == Some(&cheap)
                && self.merge_generation == merge_gen
                && self.checked_at.is_some_and(|checked| now >= checked)
                && self
                    .run_state_deadline
                    .is_none_or(|deadline| now as f64 <= deadline)
            {
                self.checked_at = Some(now);
                return Ok(false);
            }
            let (sessions, directories) = shared::records(app)?;
            let lists = sources::AirLists::load(&app.data_root)?;
            let mut inputs = Inputs::from_snapshot(
                &app.data_root,
                cheap.board(&app.data_root)?,
                sessions,
                directories,
                &mut store.db,
            )?;
            inputs.provider_names = crate::ws_chat_native::provider::provider_names_with_home(
                &app.data_root,
                &app.home_dir,
            );
            inputs.agy_accounts = Arc::new(multicc_core::agy_accounts::AgyAccountNameIndex::load(
                &multicc_core::agy_accounts::effective_home(&app.home_dir),
            ));
            let has_prior_chat = inputs.records.values().any(|r| {
                r["kind"] == "chat"
                    && r["taskExecutionSlot"] != true
                    && !matches!(text(&r["type"]), "aux" | "gateway")
            });
            let default_runtime = if has_prior_chat {
                None
            } else {
                default_smart_runtime(&app.data_root, &app.home_dir, &inputs)
            };
            let history_root = app.data_root.join("chat_history");
            let schedules =
                crate::app::cron_list::bound_task_schedules(&app.data_root, &app.package_root);
            let has_terminals = inputs
                .records
                .values()
                .any(|r| r["kind"] == "terminal" && !matches!(text(&r["type"]), "aux" | "gateway"));
            let live_terminals = if has_terminals {
                app.terminals.live_sessions_sync(true)
            } else {
                std::collections::BTreeMap::new()
            };
            let (snapshot, deadline) = project(
                &history_root,
                &mut self.transcript_ts_cache,
                &mut store.db,
                &inputs,
                &lists,
                &schedules,
                Some(&app.session_merge),
                default_runtime,
                &live_terminals,
                now as f64,
            )?;
            let stable = sources::CheapStamp::capture(app, store)?.as_ref() == Some(&cheap)
                && app.session_merge.generation() == merge_gen;
            if !stable {
                last_projection = Some((snapshot, deadline, merge_gen, now));
                continue;
            }
            if !self.opened {
                let epoch = random_uuid_v4().map_err(|e| e.to_string())?;
                self.command(json!({"op":"open","epoch":epoch}))?;
                self.opened = true;
            }
            let mut id_order: Vec<String> = snapshot["tasks"]
                .as_array()
                .map(|rows| {
                    rows.iter()
                        .filter_map(|row| row["id"].as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            id_order.sort();
            let event =
                self.command(json!({"op":"apply","snapshot":snapshot,"idOrder":id_order}))?;
            self.cheap = Some(cheap);
            self.merge_generation = merge_gen;
            self.run_state_deadline = deadline;
            self.checked_at = Some(now);
            return Ok(!event.is_null());
        }
        // Sources kept mutating during all 3 attempts. Publish the most recent
        // computed snapshot without caching `self.cheap` so the next call
        // immediately re-validates instead of failing the request with HTTP 500.
        if let Some((snapshot, deadline, merge_gen, now)) = last_projection {
            if !self.opened {
                let epoch = random_uuid_v4().map_err(|e| e.to_string())?;
                self.command(json!({"op":"open","epoch":epoch}))?;
                self.opened = true;
            }
            let mut id_order: Vec<String> = snapshot["tasks"]
                .as_array()
                .map(|rows| {
                    rows.iter()
                        .filter_map(|row| row["id"].as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            id_order.sort();
            let event =
                self.command(json!({"op":"apply","snapshot":snapshot,"idOrder":id_order}))?;
            self.cheap = None;
            self.merge_generation = merge_gen;
            self.run_state_deadline = deadline;
            self.checked_at = Some(now);
            return Ok(!event.is_null());
        }
        Err("Air sources changed during projection".to_owned().into())
    }

    fn sync(&mut self, app: &App, command: Value) -> Result<Value> {
        if let Err(failure) = self.refresh(app) {
            if self.checked_at.is_none() {
                return Err(failure);
            }
        }
        let mut answer = self.command(command)?;
        answer["checkedAt"] = json!(self.checked_at);
        answer["degraded"] = json!(self.issue.is_some());
        if let Some(issue) = &self.issue {
            answer["issue"] = issue.clone();
        }
        Ok(answer)
    }
}

fn ensure_merge_observer(app: &Arc<App>) {
    if app.session_merge.has_observer() {
        return;
    }
    let weak = Arc::downgrade(app);
    let scheduled = Arc::new(AtomicBool::new(false));
    app.session_merge.set_observer(Arc::new(move || {
        if scheduled.swap(true, Ordering::AcqRel) {
            return;
        }
        let Some(app) = weak.upgrade() else {
            scheduled.store(false, Ordering::Release);
            return;
        };
        let scheduled_task = Arc::clone(&scheduled);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                scheduled_task.store(false, Ordering::Release);
                let _ = refresh_after_write(&app).await;
            });
        } else {
            scheduled.store(false, Ordering::Release);
        }
    }));
}

async fn with_index<T: Send + 'static>(
    app: &Arc<App>,
    operation: impl FnOnce(&App, &mut Index) -> Result<T> + Send + 'static,
) -> std::result::Result<T, String> {
    ensure_merge_observer(app);
    let app = app.clone();
    tokio::task::spawn_blocking(move || {
        let mut index = app
            .air_read_model
            .lock()
            .map_err(|_| "Air index lock poisoned".to_owned())?;
        operation(&app, &mut index).map_err(|error| error.code)
    })
    .await
    .map_err(|error| error.to_string())?
}

/// After a durable source write, refresh the same index used by HTTP and WebSocket.
/// A projection failure leaves the prior publication available for subsequent sync.
pub(crate) async fn refresh_after_write(app: &Arc<App>) -> std::result::Result<(), String> {
    with_index(app, |app, index| index.refresh(app)).await
}

/// Subscribe before replaying the client's cursor. Notifications can coalesce, so
/// each wake calls `socket_sync` with the last cursor actually sent to the client.
pub(crate) async fn subscribe(app: &Arc<App>) -> std::result::Result<watch::Receiver<()>, String> {
    with_index(app, |_, index| {
        Ok(index
            .publication
            .get_or_insert_with(|| watch::channel(()).0)
            .subscribe())
    })
    .await
}

/// Replay bounded deltas or a reset, with day-specific task counts and health.
pub(crate) async fn socket_sync(
    app: &Arc<App>,
    cursor: String,
    day_start: f64,
) -> std::result::Result<Value, String> {
    with_index(app, move |app, index| {
        index.sync(
            app,
            json!({"op":"sync","since":cursor,"dayStart":day_start}),
        )
    })
    .await
}

#[allow(dead_code)]
// kept: not reachable from the Rust front door yet; wiring lands with the remaining no-node batches
pub(crate) async fn changes(app: &Arc<App>, cursor: String) -> std::result::Result<Value, String> {
    with_index(app, move |app, index| {
        index.refresh(app)?;
        index.command(json!({"op":"changes","since":cursor}))
    })
    .await
}

/// Run after the record owner and task store are available, before accepting
/// new turns. Each interrupted operation retains its identity on failure.
pub(crate) async fn recover_pending_operations(
    app: &Arc<App>,
) -> std::result::Result<Value, String> {
    let _write = app.task_routes_write.lock().await;
    let root = app.data_root.clone();
    let (assignments, moves) = tokio::task::spawn_blocking(move || {
        if !shared::store_file(&root)
            .try_exists()
            .map_err(|error| error.to_string())?
        {
            return Ok::<_, String>((Value::Null, Value::Null));
        }
        let mut store = shared::store(&root)?;
        Ok((
            shared::store_call(
                &mut store,
                json!({"op":"list","kind":"task-employee:session-fence"}),
            )?,
            shared::store_call(&mut store, json!({"op":"list","kind":"task:relocation"}))?,
        ))
    })
    .await
    .map_err(|error| error.to_string())??;
    let maintenance = workspace::recover_pending(app, &assignments)
        .await
        .map_err(|error| error.code)?;
    let mut employees = Vec::new();
    for entry in assignments
        .as_array()
        .into_iter()
        .flatten()
        .filter(|entry| entry["airAssignment"] == true)
    {
        let request = json!({"taskId":entry["taskId"],"body":{"assigneeEmployeeId":entry["target"],"expectedVersion":entry["baselineVersion"]}});
        let result = employee::assign(app, request).await;
        employees.push(match result {
            Ok(value) => value,
            Err(error) => json!({"taskId":entry["taskId"],"ok":false,"error":error.code}),
        });
    }
    let mut relocations = Vec::new();
    for entry in moves.as_array().into_iter().flatten() {
        let request = json!({"taskId":entry["taskId"],"body":{"dirId":entry["targetDirId"],"carry":entry["carry"]}});
        let result = relocate_task(app, request).await;
        relocations.push(match result {
            Ok(value) => value,
            Err(error) => json!({"taskId":entry["taskId"],"ok":false,"error":error}),
        });
    }
    Ok(
        json!({"workspaceMaintenance":maintenance,"employeeAssignments":employees,"relocations":relocations}),
    )
}

fn csv(value: &Value) -> Value {
    json!(js_string(value)
        .split(',')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>())
}

fn read_model(app: &Arc<App>, request: &Value) -> Result<Value> {
    ensure_merge_observer(app);
    // Take the index lock before assembly so an older capture cannot publish
    // after a newer one. All filesystem and SQLite work is off the async worker.
    let mut index = app
        .air_read_model
        .lock()
        .map_err(|_| "Air index lock poisoned".to_owned())?;
    let op = text(&request["op"]);
    if matches!(op, "snapshot" | "page") {
        index.refresh(app)?;
    }
    match op {
        "snapshot" => index.command(json!({"op":"serialized"})),
        "page" => {
            let mut options = request.clone();
            options.as_object_mut().unwrap().shift_remove("op");
            let visits = request["visits"].as_str().map(|s| {
                String::from_utf16_lossy(&s.encode_utf16().take(10000).collect::<Vec<_>>())
            });
            options["visits"] = visits
                .as_deref()
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or_else(|| json!({}));
            options["ids"] = request.get("ids").map(csv).unwrap_or(Value::Null);
            index.command(json!({"op":"page","options":options}))
        }
        _ => {
            let day = num(&request["dayStart"]);
            let command = if truth(&request["cursor"]) {
                json!({"op":"sync","since":js_string(&request["cursor"]),"dayStart":day})
            } else {
                let include = request.get("include").map(csv).unwrap_or_else(|| json!([]));
                json!({"op":"bootstrap","include":include,"dayStart":day})
            };
            index.sync(app, command)
        }
    }
}

fn read_list(root: &Path, kind: &str, field: &str) -> std::result::Result<Vec<Value>, String> {
    let file = root.join(format!("{kind}.json"));
    let value = durable_state::load_or_recover(&file)
        .map_err(|error| format!("{kind}: unreadable file: {error}"))?;
    Ok(value
        .and_then(|value| js::to_serde(&value)[field].as_array().cloned())
        .unwrap_or_default())
}

fn load_list(root: &Path, kind: &str, field: &str) -> Vec<Value> {
    read_list(root, kind, field).unwrap_or_else(|error| {
        eprintln!("[multicc/air] {error}");
        Vec::new()
    })
}

fn save_list(root: &Path, kind: &str, value: &Value, code: &str, message: &str) -> Result<()> {
    durable_state::save_compact(&root.join(format!("{kind}.json")), kind, &value.to_string())
        .map_err(|error| {
            eprintln!("[multicc/{kind}] save failed: {error}");
            Failure::new(500, code, message)
        })
}

fn normalize_ids(values: &[Value], limit: usize, known: &HashSet<&str>) -> Vec<String> {
    let mut seen = HashSet::new();
    values
        .iter()
        .filter_map(Value::as_str)
        .map(js_trim)
        .filter(|id| !id.is_empty() && seen.insert(*id))
        .take(limit)
        .filter(|id| known.contains(id))
        .map(str::to_owned)
        .collect()
}

fn read_ids(root: &Path, kind: &str, limit: usize, known: &HashSet<&str>) -> Vec<String> {
    normalize_ids(&load_list(root, kind, "taskIds"), limit, known)
}

pub(crate) fn pins(root: &Path, state: &Value, shell: &Value) -> Vec<String> {
    let visible = air::visible(state, shell);
    let known = visible.iter().filter_map(|t| t["id"].as_str()).collect();
    read_ids(root, "air-pins", 100, &known)
}

fn task_id<'a>(request: &'a Value, known: &HashSet<&str>) -> Result<&'a str> {
    let id = js_trim(text(&request["taskId"]));
    if id.is_empty() {
        return Err(Failure::new(400, "task_id_required", "taskId is required"));
    }
    if !known.contains(id) {
        return Err(Failure::new(404, "task_not_found", "任务不存在"));
    }
    Ok(id)
}

fn problem(task: &Value, inputs: &Inputs, facts: &Value, now: f64) -> (Value, f64) {
    let state = cards::run_state(task, facts, now);
    let record = inputs.record(event_session(task));
    let rs = &record["taskState"];
    let at = [
        num(&rs["endedAt"]),
        num(&rs["pendingUserInput"]["createdAt"]),
        num(&rs["lastTurnEndedAt"]),
    ]
    .into_iter()
    .find(|at| *at != 0.)
    .unwrap_or(0.)
    .max(0.);
    (
        if matches!(text(&state), "error" | "waiting") {
            state
        } else {
            Value::Null
        },
        at,
    )
}

fn effective_ignores(
    items: &[Value],
    tasks: &[Value],
    inputs: &Inputs,
    facts: &Value,
    now: f64,
) -> Vec<Value> {
    let mut seen = HashSet::new();
    let tasks = tasks
        .iter()
        .map(|t| (text(&t["id"]), t))
        .collect::<std::collections::HashMap<_, _>>();
    items
        .iter()
        .filter_map(|entry| {
            let id = js_trim(entry["taskId"].as_str()?);
            if id.is_empty() || !seen.insert(id.to_owned()) {
                return None;
            }
            let kind = if matches!(text(&entry["kind"]), "error" | "waiting") {
                &entry["kind"]
            } else {
                &Value::Null
            };
            Some(json!({"taskId":id,"kind":kind,"stamp":num(&entry["stamp"])}))
        })
        .take(500)
        .filter(|entry| {
            let Some(task) = tasks.get(text(&entry["taskId"])) else {
                return false;
            };
            let stamp = num(&entry["stamp"]);
            let updated = num(&task["updatedAt"]);
            if entry["kind"].is_null() {
                return updated <= stamp;
            }
            let (kind, at) = problem(task, inputs, facts, now);
            kind == entry["kind"] && at <= stamp && (at > 0. || updated <= stamp)
        })
        .collect()
}

fn ignored_ids(ignores: &[Value]) -> Vec<&Value> {
    ignores.iter().map(|entry| &entry["taskId"]).collect()
}

fn lists(root: &Path, request: &Value, inputs: &Inputs) -> Result<Value> {
    let visible = air::visible(&inputs.board, &json!(inputs.shell));
    let known = visible
        .iter()
        .filter_map(|t| t["id"].as_str())
        .collect::<HashSet<_>>();
    let op = text(&request["op"]);
    if op == "todos-ignore" {
        let id = task_id(request, &known)?;
        let facts = run_facts(&inputs.records);
        let now = shared::now() as f64;
        let stored = load_list(root, "air-todo-ignores", "items");
        let mut ignores = effective_ignores(&stored, &visible, inputs, &facts, now);
        let existing = ignores.iter().position(|entry| entry["taskId"] == id);
        let kind = if let Some(i) = existing {
            ignores.remove(i)["kind"].clone()
        } else {
            let task = visible
                .iter()
                .find(|task| task["id"] == id)
                .expect("visible id");
            let (kind, at) = problem(task, inputs, &facts, now);
            if kind.is_null() {
                return Err(Failure::new(
                    400,
                    "todo_ignore_not_applicable",
                    "只有出错或等待回复的任务可以忽略",
                ));
            }
            if ignores.len() >= 500 {
                return Err(Failure::new(
                    409,
                    "todo_ignore_limit_reached",
                    "最多只能忽略 500 个任务",
                ));
            }
            let stamp = [at, num(&task["updatedAt"]), shared::now() as f64]
                .into_iter()
                .find(|n| *n > 0.)
                .unwrap_or_default();
            ignores.push(json!({"taskId":id,"kind":kind,"stamp":stamp}));
            kind
        };
        save_list(
            root,
            "air-todo-ignores",
            &json!({"items":ignores}),
            "todo_ignore_save_failed",
            "忽略状态无法保存",
        )?;
        return Ok(
            json!({"ignored":existing.is_none(),"kind":kind,"taskIds":ignored_ids(&ignores),
            "todos":read_ids(root,"air-todos",500,&known)}),
        );
    }

    let (kind, label, prefix, limit) = if op.starts_with("pins-") {
        ("air-pins", " Pin", "pin", 100)
    } else {
        ("air-todos", "标记待办", "todo", 500)
    };
    let ids = if op.ends_with("-replace") {
        normalize_ids(
            request["taskIds"].as_array().map_or(&[], Vec::as_slice),
            limit,
            &known,
        )
    } else {
        let mut ids = read_ids(root, kind, limit, &known);
        if op.ends_with("-read") {
            return Ok(json!(ids));
        }
        let id = task_id(request, &known)?;
        if let Some(index) = ids.iter().position(|old| old == id) {
            ids.remove(index);
        } else {
            if ids.len() == limit {
                return Err(Failure::new(
                    409,
                    format!("{prefix}_limit_reached"),
                    format!("最多只能{label} {limit} 个任务"),
                ));
            }
            ids.push(id.into());
        }
        ids
    };
    save_list(
        root,
        kind,
        &json!({"taskIds":ids}),
        &format!("{prefix}_save_failed"),
        &format!("{} state could not be saved", label.trim()),
    )?;
    Ok(json!(ids))
}

fn archive_inactive(
    root: &Path,
    store: &mut TaskStore,
    inputs: &mut Inputs,
    live: &HashSet<String>,
) -> Result<Value> {
    let mut busy_sessions = live.clone();
    let mut busy_tasks = Vec::new();
    let mut protected_tasks = HashSet::new();
    let mut activity = Map::new();
    let visible = air::visible(&inputs.board, &Value::Array(inputs.shell.clone()));
    let known: HashSet<&str> = visible.iter().filter_map(|t| t["id"].as_str()).collect();
    for id in read_ids(root, "air-pins", 100, &known)
        .into_iter()
        .chain(read_ids(root, "air-todos", 500, &known))
    {
        protected_tasks.insert(id);
    }
    for (id, record) in &inputs.records {
        if record["kind"] != "chat" {
            continue;
        }
        activity.insert(id.clone(), record["lastWorkAt"].clone());
        let workspace_live = matches!(
            text(&record["workspaceState"]),
            "awake" | "hibernating" | "thawing"
        ) || (truth(&record["worktreePath"])
            && Path::new(text(&record["worktreePath"])).exists());
        if workspace_live {
            for bound in [&record["taskBoundTaskId"], &record["taskState"]["taskId"]] {
                if let Some(tid) = bound.as_str().filter(|tid| !tid.is_empty()) {
                    protected_tasks.insert(tid.to_owned());
                }
            }
        }
        if matches!(
            text(session_run_state(record)),
            "running" | "queued" | "waiting" | "background"
        ) {
            busy_sessions.insert(id.clone());
        }
        if busy_sessions.contains(id) {
            busy_tasks.extend(
                [&record["taskBoundTaskId"], &record["taskState"]["taskId"]]
                    .into_iter()
                    .filter(|id| truth(id)),
            );
        }
    }
    let mut retention_activity = Map::new();
    if let Ok(rows) = shared::store_call(store, json!({"op":"list","kind":"retention-activity"})) {
        if let Some(items) = rows.as_array() {
            for item in items {
                if let Some(tid) = item["taskId"].as_str().filter(|s| !s.is_empty()) {
                    retention_activity.insert(tid.to_owned(), item.clone());
                }
            }
        }
    }
    // `retention-activity` rows are keyed by task id and may not include a `taskId` field in body.
    for task in &visible {
        let tid = text(&task["id"]);
        if !tid.is_empty() && !retention_activity.contains_key(tid) {
            if let Ok(row) = shared::store_call(
                store,
                json!({"op":"get","kind":"retention-activity","id":tid}),
            ) {
                if row.is_object() {
                    retention_activity.insert(tid.to_owned(), row);
                }
            }
        }
    }
    let protected_list: Vec<String> = protected_tasks.into_iter().collect();
    let at = shared::now();
    let eligible = air::inactive_done(
        &inputs.board,
        &json!({
            "shellTasks":inputs.shell,
            "busySessions":busy_sessions,
            "busyTasks":busy_tasks,
            "protectedTasks":protected_list,
            "retentionActivity":retention_activity,
            "includeInactiveActive":true,
            "activity":activity,
            "now":at,
        }),
    );
    let mut archived = Vec::new();
    for id in eligible.as_array().into_iter().flatten() {
        let task = board::resolve(&inputs.board, text(id));
        if shared::mutation_fenced(store, &task)? {
            continue;
        }
        board::apply(
            &mut inputs.board,
            &json!({"action":"lifecycle","operation":"archive","taskId":id,"now":at}),
        )?;
        archived.push(id);
    }
    if !archived.is_empty() {
        shared::persist(root, &mut inputs.board).map_err(|error| {
            eprintln!("[multicc/air] archive failed: {error}");
            Failure::new(500, "archive_failed", "归档保存失败")
        })?;
    }
    Ok(json!({"ok":true,"archived":archived}))
}

/// Run the 30-day inactive auto-archive pass safely in the background or when
/// reclaiming capacity. Returns the number of newly archived tasks.
pub(crate) async fn run_archive_inactive(app: &Arc<App>) -> std::result::Result<usize, String> {
    let live = shared::busy_sessions(app).await?;
    let state = app.clone();
    let count = tokio::task::spawn_blocking(move || -> Result<usize> {
        let mut store = shared::store(&state.data_root)?;
        let mut inputs = Inputs::load(&state, &mut store)?;
        let out = archive_inactive(&state.data_root, &mut store, &mut inputs, &live)?;
        Ok(out["archived"].as_array().map_or(0, Vec::len))
    })
    .await
    .map_err(|err| err.to_string())?
    .map_err(|err| err.code)?;
    if count > 0 {
        let _ = refresh_after_write(app).await;
    }
    Ok(count)
}

/// Periodic background worker for `--no-node`: archives stale >30-day inactive
/// tasks (preserving full history) shortly after startup and once per day.
pub(crate) async fn run_archive_inactive_loop(app: Arc<App>) {
    if std::env::var("MULTICC_DISABLE_AUTO_ARCHIVE").as_deref() == Ok("1") {
        return;
    }
    tokio::time::sleep(std::time::Duration::from_secs(15)).await;
    loop {
        match run_archive_inactive(&app).await {
            Ok(count) if count > 0 => {
                eprintln!("[multicc/air] auto-archived {count} inactive tasks (>30d)");
            }
            Ok(_) => {}
            Err(error) => {
                eprintln!("[multicc/air] auto-archive failed: {error}");
            }
        }
        tokio::time::sleep(std::time::Duration::from_secs(24 * 60 * 60)).await;
    }
}

pub(super) fn supports(op: &str) -> bool {
    matches!(
        op,
        "snapshot"
            | "sync"
            | "page"
            | "topics"
            | "archive-inactive"
            | "reclaim"
            | "resolve"
            | "pins-read"
            | "pins-replace"
            | "pins-toggle"
            | "todos-read"
            | "todos-replace"
            | "todos-toggle"
            | "todos-ignore"
            | "task-detail-scope"
            | "task-open"
            | "roles"
            | "employee"
            | "reconcile"
            | "create-task"
    )
}

async fn create_task(app: &Arc<App>, request: Value) -> Result<Value> {
    let run = |app: &Arc<App>, body: Value| {
        let app = app.clone();
        async move {
            tokio::task::spawn_blocking(move || {
                let mut store = shared::store(&app.data_root)?;
                let inputs = Inputs::load(&app, &mut store)?;
                creation::create(&app, &mut store, &inputs, &body)
            })
            .await
            .map_err(|err| Failure::from(err.to_string()))?
        }
    };
    let body = request["body"].clone();
    let first = run(app, body.clone()).await;
    match first {
        Err(ref failure) if failure.code == "task_shell_task_limit" => {
            let dir_id = text(&body["dirId"]);
            if !dir_id.is_empty()
                && crate::app::task_routes::native::ensure_task_slot(app, dir_id)
                    .await
                    .unwrap_or_else(|error| {
                        eprintln!("[multicc/retention] ensure slot failed: {error}");
                        false
                    })
            {
                return run(app, body).await;
            }
            first
        }
        other => other,
    }
}

pub(super) async fn call(app: &Arc<App>, request: Value) -> Result<Value> {
    if request["op"] == "topics" {
        return topics::run(app, request["infer"] == true, &request["body"]).await;
    }
    if request["op"] == "reconcile" {
        return evidence::reconcile(app, request).await;
    }
    if request["op"] == "reclaim" {
        return workspace::reclaim(app, &request).await;
    }
    if request["op"] == "employee" {
        return employee::assign(app, request).await;
    }
    if request["op"] == "create-task" {
        return create_task(app, request).await;
    }
    if request["op"] == "task-open" {
        if let Some(fast) = fast_open::try_open(app, &request).await? {
            return Ok(fast);
        }
    }
    let needs_board_write_lock = matches!(text(&request["op"]), "task-open" | "task-detail-scope");
    let is_task_open_fallback = request["op"] == "task-open";
    let board_guard = if needs_board_write_lock {
        Some(app.task_routes_write.lock().await)
    } else {
        None
    };
    let live = if request["op"] == "archive-inactive" {
        shared::busy_sessions(app).await?
    } else {
        HashSet::new()
    };
    let app_clone = app.clone();
    let result = tokio::task::spawn_blocking(move || {
        let op = text(&request["op"]);
        if matches!(op, "snapshot" | "sync" | "page") {
            return read_model(&app_clone, &request);
        }
        let mut store = shared::store(&app_clone.data_root)?;
        let mut inputs = Inputs::load(&app_clone, &mut store)?;
        match op {
            "archive-inactive" => {
                archive_inactive(&app_clone.data_root, &mut store, &mut inputs, &live)
            }
            "resolve" => resolve(&mut store, &inputs, &request),
            "task-detail-scope" | "task-open" => {
                if creation::bind(&app_clone, &mut store, &inputs, text(&request["taskId"]))?
                    .is_some()
                {
                    inputs = Inputs::load(&app_clone, &mut store)?;
                }
                let detail = detail(&mut store, &inputs, &request)?;
                if op == "task-open" {
                    if let Err(error) = mark_seen(
                        &app_clone.data_root,
                        &mut inputs.board,
                        text(&detail["taskId"]),
                    ) {
                        eprintln!("[multicc/air] mark seen: {error}");
                    }
                }
                Ok(detail)
            }
            "roles" => detail(&mut store, &inputs, &request),
            _ => lists(&app_clone.data_root, &request, &inputs),
        }
    })
    .await
    .map_err(|err| err.to_string())?;
    drop(board_guard);
    if is_task_open_fallback && result.is_ok() {
        let app = app.clone();
        tokio::spawn(async move {
            if let Err(error) = refresh_after_write(&app).await {
                eprintln!("[multicc/air] refresh after fallback open: {error}");
            }
        });
    }
    result
}

fn mark_seen(root: &Path, state: &mut Value, id: &str) -> std::result::Result<(), String> {
    let task = board::resolve(state, id);
    let result = cards::attention(&json!({"action":"seen","task":task,"at":shared::now()}));
    if result["changed"] == true {
        state["tasks"][text(&task["id"])] = result["task"].clone();
        shared::persist(root, state)?;
    }
    Ok(())
}

fn resolve(store: &mut TaskStore, inputs: &Inputs, q: &Value) -> Result<Value> {
    let mut id = if truth(&q["task"]) {
        js_string(&q["task"])
    } else {
        String::new()
    };
    if id.is_empty() && truth(&q["session"]) {
        let session = js_string(&q["session"]);
        let record = inputs.records.get(&session).unwrap_or(&Value::Null);
        let task = store.chat_task_for_session(&session)?;
        id = text(first(&record["taskBoundTaskId"], &task["id"])).to_owned();
    }
    if id.is_empty() && truth(&q["shell"]) {
        let shell = store.shell_record(&js_string(&q["shell"]))?;
        id = text(first(&shell["currentTaskId"], &shell["activeTaskId"])).to_owned();
    }
    if id.is_empty() {
        return Ok(json!({"taskId":null,"dirId":null}));
    }
    let task = board::resolve(&inputs.board, &id);
    let entry = inputs
        .shell
        .iter()
        .find(|row| row["id"] == id)
        .unwrap_or(&task);
    if entry.is_null() {
        return Err(Failure::new(404, "task_not_found", "任务不存在"));
    }
    let record = inputs.record(session_id(entry));
    Ok(json!({"taskId":id,"dirId":inputs.dir(entry,record)}))
}

fn detail(store: &mut TaskStore, inputs: &Inputs, q: &Value) -> Result<Value> {
    let id = text(&q["taskId"]);
    let mut task = board::resolve(&inputs.board, id);
    let entry = inputs
        .shell
        .iter()
        .find(|entry| entry["id"] == id)
        .cloned()
        .unwrap_or_else(|| task.clone());
    if entry.is_null()
        || entry["embedded"] == true
        || (truth(&entry["separatedFromTaskId"]) && !truth(&entry["ready"]))
    {
        return Err(Failure::new(404, "task_not_found", "任务不存在"));
    }
    if task.is_null() {
        task = entry.clone();
    }
    let task_id = text(&task["id"]);
    let access = task_access(store, &entry, &task, &inputs.records)?;
    let sid = first(session_id(&entry), session_id(&task));
    let record = inputs.record(sid);
    let dir_id = inputs.dir(&task, record);
    let directory = inputs
        .directories
        .iter()
        .find(|d| !dir_id.is_null() && d["id"] == dir_id)
        .unwrap_or(&Value::Null);
    let open = q["op"] == "task-open";
    if q["op"] == "roles" {
        if access["readOnly"] == true {
            return Err(Failure::new(409, "task_not_writable", "任务为只读"));
        }
        if shared::mutation_fenced(store, &task)? {
            return Err(Failure::new(409, "task_busy", "任务正在更新归属"));
        }
        return shared::store_call(
            store,
            json!({
                "op":"rule","action":"roleUpdate","taskId":task_id,"input":q["body"],
                "record":record,"directory":directory,"now":shared::now(),
            }),
        )
        .map_err(store_failure);
    }
    if q["visit"] == true || (open && q.get("visit").is_none()) {
        shared::store_call(store, json!({"op":"retentionVisit","id":task_id}))?;
    }
    let roles = if inputs.shell.iter().any(|entry| entry["id"] == task_id) {
        shared::store_call(store, json!({
            "op":"rule","action":"roleCurrent","taskId":task_id,"record":record,"directory":directory,
        })).map_err(store_failure)?
    } else {
        json!({"taskId":task_id,"version":0,"bindings":[]})
    };
    let readonly = access["readOnly"] == true;
    let source_sid = &access["sourceSessionId"];
    if open {
        let r = if readonly {
            inputs.record(source_sid)
        } else {
            record
        };
        let allowed = r["kind"] == "chat"
            && r["taskExecutionSlot"] != true
            && !matches!(text(&r["type"]), "aux" | "gateway");
        let session = allowed.then(|| {
            json!({
                "id":r["id"],"kind":"chat","dirId":r["dirId"],"label":r["label"],"cli":r["cli"],
                "cwd":first(&r["worktreePath"],&directory["path"]),"createdAt":r["createdAt"],
                "taskBoundTaskId":r["taskBoundTaskId"],"autoCommit":r["autoCommit"] != false,
                "autoSync":r["autoSync"] != false,
            })
        });
        return Ok(json!({
            "ok":true,"taskId":task_id,"readOnly":readonly,"sessionId":sid,"sourceSessionId":source_sid,
            "configuration":allowed.then(||runtime(r,true,inputs.provider_name(r),inputs.agy_account_name(r))),"roleBindings":roles,"session":session,
        }));
    }
    let mut sessions = board::run_ids(&task);
    sessions.extend([sid.clone(), source_sid.clone()].into_iter().filter(truth));
    sessions.extend(
        entry["historySessionIds"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|id| truth(id))
            .cloned(),
    );
    let sessions = board::unique(sessions);
    let snapshots = entry["snapshotIds"].as_array().cloned().unwrap_or_default();
    let mut task_dto = shared::task_dto(
        &inputs.board,
        &task,
        &inputs.records.values().cloned().collect::<Vec<_>>(),
        multicc_core::task_domain::host::Facts::default().host(),
    );
    let history_root = inputs.history_root.as_path();
    let mut detail_cache = LastMessageTsCache::default();
    let mut detail_db = None;
    let mut persisted_last: f64 = 0.0;
    for session_val in &sessions {
        if let Some(session_str) = session_val.as_str() {
            if let Some(ts) =
                detail_cache.last_message_ts(history_root, session_str, &mut detail_db)
            {
                persisted_last = persisted_last.max(ts);
            }
        }
    }
    if persisted_last > 0.0 {
        task_dto["lastMessageAt"] = json!(persisted_last);
        if persisted_last > num(&task_dto["lastTs"]) {
            task_dto["lastTs"] = json!(persisted_last);
        }
    }
    let admission = admission(store)?;
    let card = resource(
        &entry,
        record,
        &task,
        &dir_id,
        &access,
        &admission,
        inputs.provider_name(record),
    );
    let exec_status = text(&task_dto["runState"]);
    let exec_status = if exec_status.is_empty() {
        "idle"
    } else {
        exec_status
    };
    let execution = json!({
        "sessionId": sid,
        "status": exec_status,
        "busy": matches!(exec_status, "starting" | "running" | "queued"),
        "pending": exec_status == "waiting" || truth(&record["taskState"]["pendingUserInput"]),
        "goalState": record["taskState"]["goalState"],
    });
    Ok(json!({
        "ok":true,"task":task_dto,"execution":execution,"readOnly":readonly,"sessionId":sid,"sourceSessionId":source_sid,
        "resource":card["resource"],"configuration":runtime(record,false,inputs.provider_name(record),inputs.agy_account_name(record)),"roleBindings":roles,
        "messageScope":{"sessionIds":sessions,"snapshotIds":snapshots,"streaming":[]},
    }))
}

fn store_failure(error: String) -> Failure {
    if let Some(facts) = error
        .strip_prefix("TASK_RULE:")
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
    {
        return Failure::new(
            facts["status"].as_u64().unwrap_or(500) as u16,
            text(&facts["code"]),
            text(&facts["message"]),
        );
    }
    Failure::from(error)
}

pub(crate) fn chat_session(app: &App, id: &str) -> std::result::Result<Value, String> {
    let inner = || -> Result<Value> {
        let mut store = shared::store(&app.data_root)?;
        let inputs = Inputs::load(app, &mut store)?;
        let card = board::resolve(&inputs.board, id);
        if card.is_null() {
            return Err(Failure::new(404, "task_not_found", "任务不存在"));
        }
        let id = text(&card["id"]);
        if let Some(created) = creation::bind(app, &mut store, &inputs, id)? {
            return Ok(json!({"ok":true,"sessionId":created["sessionId"],"created":true}));
        }
        let request = json!({"op":"task-open","taskId":id,"visit":false});
        let entry = detail(&mut store, &inputs, &request)?;
        if entry["readOnly"] == true {
            let mut entry = entry;
            entry["sessionId"] = Value::Null;
            return Ok(entry);
        }
        if entry["sessionId"].is_string() && entry["session"].is_object() {
            return Ok(json!({"ok":true,"sessionId":entry["sessionId"],"created":false}));
        }
        Err(Failure::new(409, "directory_not_found", "工作目录无效"))
    };
    match inner() {
        Ok(value) => Ok(value),
        Err(failure) if failure.status < 500 => Ok(json!({
            "reply":{"status":failure.status,"body":{"error":failure.code}},
        })),
        Err(failure) => Err(failure.code),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn air_projection_uses_last_persisted_message_ts_across_all_roles_and_reorders() {
        let dir = std::env::temp_dir().join(format!(
            "multicc-air-last-msg-ts-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let history_root = dir.join("chat_history");
        std::fs::create_dir_all(&history_root).unwrap();

        let board = json!({
            "version": 1,
            "revision": 1,
            "modules": {
                "mod_1": {"id": "mod_1", "name": "待归类", "source": "classify", "dirId": "dir_1"}
            },
            "tasks": {
                "tsk_a": {
                    "id": "tsk_a",
                    "moduleId": "mod_1",
                    "title": "Task A",
                    "status": "active",
                    "chatSessionId": "sess_a",
                    "createdAt": 1000,
                    "updatedAt": 1000,
                    "refs": [{"sessionId": "sess_a", "dirId": "dir_1", "ts": 1000}]
                },
                "tsk_b": {
                    "id": "tsk_b",
                    "moduleId": "mod_1",
                    "title": "Task B",
                    "status": "active",
                    "chatSessionId": "sess_b",
                    "createdAt": 2000,
                    "updatedAt": 2000,
                    "refs": [{"sessionId": "sess_b", "dirId": "dir_1", "ts": 2000}]
                }
            }
        });
        let sessions = vec![
            json!({"id": "sess_a", "dirId": "dir_1", "kind": "chat", "cli": "claude"}),
            json!({"id": "sess_b", "dirId": "dir_1", "kind": "chat", "cli": "claude"}),
        ];
        let directories =
            vec![json!({"id": "dir_1", "name": "repo", "path": dir.to_string_lossy()})];

        // Seed sess_a with user + assistant(error) + system message ending at 3500,
        // while task_board refs[].ts is still 1000 (no Aux classification).
        std::fs::write(
            history_root.join("sess_a.json"),
            concat!(
                "{\"role\":\"user\",\"content\":\"hello\",\"ts\":1500}\n",
                "{\"role\":\"assistant\",\"content\":\"failed\",\"error\":true,\"ts\":2800}\n",
                "{\"role\":\"system\",\"kind\":\"auto_route\",\"ts\":3500}\n"
            ),
        )
        .unwrap();
        std::fs::write(
            history_root.join("sess_b.json"),
            "{\"role\":\"user\",\"content\":\"hi\",\"ts\":2500}\n",
        )
        .unwrap();

        let mut store = shared::store(&dir).unwrap();
        let inputs =
            Inputs::from_snapshot(&dir, board, sessions.clone(), directories, &mut store).unwrap();
        let lists = sources::AirLists {
            pins: vec![],
            todos: vec![],
            ignores: vec![],
        };
        let mut ts_cache = LastMessageTsCache::default();
        let no_schedules = std::collections::HashMap::new();
        let no_terminals = std::collections::BTreeMap::new();
        let (snap1, _) = project(
            &history_root,
            &mut ts_cache,
            &mut store,
            &inputs,
            &lists,
            &no_schedules,
            None,
            None,
            &no_terminals,
            4000.0,
        )
        .unwrap();
        let tasks1 = snap1["tasks"].as_array().unwrap();
        assert_eq!(tasks1[0]["id"], "tsk_a");
        assert_eq!(tasks1[0]["lastMessageAt"], json!(3500.0));
        assert_eq!(tasks1[1]["id"], "tsk_b");
        assert_eq!(tasks1[1]["lastMessageAt"], json!(2500.0));

        // Append a new persisted message to sess_b without touching task_board.json.
        let before = sources::HistoryVersion::capture(&dir, &sessions);
        std::fs::write(
            history_root.join("sess_b.json"),
            concat!(
                "{\"role\":\"user\",\"content\":\"hi\",\"ts\":2500}\n",
                "{\"role\":\"assistant\",\"content\":\"done\",\"ts\":4200}\n"
            ),
        )
        .unwrap();
        let after = sources::HistoryVersion::capture(&dir, &sessions);
        assert_ne!(
            before, after,
            "transcript mutation must invalidate Air Version"
        );

        let (snap2, _) = project(
            &history_root,
            &mut ts_cache,
            &mut store,
            &inputs,
            &lists,
            &no_schedules,
            None,
            None,
            &no_terminals,
            5000.0,
        )
        .unwrap();
        let tasks2 = snap2["tasks"].as_array().unwrap();
        assert_eq!(tasks2[0]["id"], "tsk_b");
        assert_eq!(tasks2[0]["lastMessageAt"], json!(4200.0));
        assert_eq!(tasks2[1]["id"], "tsk_a");
        assert_eq!(tasks2[1]["lastMessageAt"], json!(3500.0));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn air_projection_marks_cron_bound_tasks_including_legacy_titles() {
        let dir = std::env::temp_dir().join(format!(
            "multicc-air-cron-mark-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let history_root = dir.join("chat_history");
        std::fs::create_dir_all(&history_root).unwrap();

        std::fs::write(
            dir.join("scheduled_tasks.json"),
            serde_json::to_string(&json!([
                {"id": "cron_old", "kind": "agent", "name": "每日投放数据", "taskId": "tsk_a", "enabled": false},
                {"id": "cron_active", "kind": "agent", "name": "每日投放数据(主)", "taskId": "tsk_a", "enabled": true},
                {"id": "cron_script", "kind": "script", "name": "脚本检查", "taskId": "tsk_b", "enabled": true}
            ]))
            .unwrap(),
        )
        .unwrap();

        let board = json!({
            "version": 1,
            "revision": 1,
            "modules": {
                "mod_1": {"id": "mod_1", "name": "待归类", "source": "classify", "dirId": "dir_1"}
            },
            "tasks": {
                "tsk_a": {
                    "id": "tsk_a",
                    "moduleId": "mod_1",
                    "title": "GapaSea 每日投放数据日报",
                    "status": "active",
                    "chatSessionId": "sess_a",
                    "createdAt": 1000,
                    "updatedAt": 1000
                },
                "tsk_b": {
                    "id": "tsk_b",
                    "moduleId": "mod_1",
                    "title": "普通任务",
                    "status": "active",
                    "chatSessionId": "sess_b",
                    "createdAt": 2000,
                    "updatedAt": 2000
                }
            }
        });
        let sessions = vec![
            json!({"id": "sess_a", "dirId": "dir_1", "kind": "chat", "cli": "claude"}),
            json!({"id": "sess_b", "dirId": "dir_1", "kind": "chat", "cli": "claude"}),
        ];
        let directories =
            vec![json!({"id": "dir_1", "name": "repo", "path": dir.to_string_lossy()})];

        let mut store = shared::store(&dir).unwrap();
        let inputs = Inputs::from_snapshot(&dir, board, sessions, directories, &mut store).unwrap();
        let lists = sources::AirLists {
            pins: vec![],
            todos: vec![],
            ignores: vec![],
        };
        let schedules = crate::app::cron_list::bound_task_schedules(&dir, &dir);
        let mut ts_cache = LastMessageTsCache::default();
        let no_terminals = std::collections::BTreeMap::new();
        let (snap, _) = project(
            &history_root,
            &mut ts_cache,
            &mut store,
            &inputs,
            &lists,
            &schedules,
            None,
            None,
            &no_terminals,
            5000.0,
        )
        .unwrap();
        let tasks = snap["tasks"].as_array().unwrap();
        let task_a = tasks.iter().find(|t| t["id"] == "tsk_a").unwrap();
        let task_b = tasks.iter().find(|t| t["id"] == "tsk_b").unwrap();

        assert_eq!(task_a["scheduled"], json!(true));
        assert_eq!(task_a["scheduleEnabled"], json!(true));
        assert_eq!(task_a["cronJobId"], json!("cron_active"));
        assert!(task_b.get("scheduled").is_none());
        assert!(task_b.get("cronJobId").is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn air_projection_uses_smart_default_runtime_when_empty_and_keeps_prior_runtime_when_present() {
        let dir = std::env::temp_dir().join(format!(
            "multicc-air-default-smart-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let home = std::env::temp_dir().join(format!(
            "multicc-air-default-smart-home-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let history_root = dir.join("chat_history");
        std::fs::create_dir_all(&history_root).unwrap();
        std::fs::create_dir_all(&home).unwrap();

        let board = json!({
            "version": 1,
            "revision": 1,
            "modules": {
                "mod_1": {"id": "mod_1", "name": "待归类", "source": "classify", "dirId": "dir_1"}
            },
            "tasks": {}
        });
        let directories =
            vec![json!({"id": "dir_1", "name": "repo", "path": dir.to_string_lossy()})];
        let mut store = shared::store(&dir).unwrap();
        let lists = sources::AirLists {
            pins: vec![],
            todos: vec![],
            ignores: vec![],
        };
        let schedules = std::collections::HashMap::new();
        let mut ts_cache = LastMessageTsCache::default();

        // 1. No prior chat sessions -> falls back to default_smart_runtime (official:global-smart).
        let mut empty_inputs =
            Inputs::from_snapshot(&dir, board.clone(), vec![], directories.clone(), &mut store)
                .unwrap();
        empty_inputs.provider_names =
            crate::ws_chat_native::provider::provider_names_with_home(&dir, &home);
        let default_rt = default_smart_runtime(&dir, &home, &empty_inputs)
            .expect("default_smart_runtime with two official providers");
        let no_terminals = std::collections::BTreeMap::new();
        let (empty_snap, _) = project(
            &history_root,
            &mut ts_cache,
            &mut store,
            &empty_inputs,
            &lists,
            &schedules,
            None,
            Some(default_rt.clone()),
            &no_terminals,
            5000.0,
        )
        .unwrap();
        assert_eq!(
            empty_snap["lastRuntime"]["providerSelection"]["mode"],
            "auto"
        );
        assert_eq!(
            empty_snap["lastRuntime"]["providerSelection"]["presetId"],
            multicc_core::run_config_presets::OFFICIAL_GLOBAL_SMART_ID
        );
        assert_eq!(
            empty_snap["lastRuntime"]["providerSelection"]["routing"]["provider"],
            "smart"
        );

        // 2. Prior chat session exists -> keeps the last configured session's runtime instead of default_rt.
        let prior_sessions = vec![json!({
            "id": "sess_prev",
            "dirId": "dir_1",
            "kind": "chat",
            "cli": "codex",
            "provider": "codex-official",
            "model": "gpt-5.4",
            "effort": "high",
            "lastWorkAt": "2026-12-24T10:00:00Z"
        })];
        let mut prior_inputs =
            Inputs::from_snapshot(&dir, board, prior_sessions, directories, &mut store).unwrap();
        prior_inputs.provider_names =
            crate::ws_chat_native::provider::provider_names_with_home(&dir, &home);
        let (prior_snap, _) = project(
            &history_root,
            &mut ts_cache,
            &mut store,
            &prior_inputs,
            &lists,
            &schedules,
            None,
            Some(default_rt),
            &no_terminals,
            6000.0,
        )
        .unwrap();
        assert_eq!(prior_snap["lastRuntime"]["cli"], "codex");
        assert_eq!(prior_snap["lastRuntime"]["provider"], "codex-official");
        assert_eq!(prior_snap["lastRuntime"]["model"], "gpt-5.4");
        assert!(prior_snap["lastRuntime"]["providerSelection"].is_null());

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn air_projection_populates_worktree_changes_from_session_merge_cache() {
        let dir = std::env::temp_dir().join(format!(
            "multicc-air-worktree-changes-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let history_root = dir.join("chat_history");
        std::fs::create_dir_all(&history_root).unwrap();

        let board = json!({
            "version": 1,
            "revision": 1,
            "modules": {
                "mod_1": {"id": "mod_1", "name": "待归类", "source": "classify", "dirId": "dir_1"}
            },
            "tasks": {
                "tsk_ahead": {
                    "id": "tsk_ahead",
                    "moduleId": "mod_1",
                    "title": "默认线路功能修改",
                    "status": "active",
                    "chatSessionId": "sess_ahead",
                    "createdAt": 1000,
                    "updatedAt": 1000
                },
                "tsk_owned": {
                    "id": "tsk_owned",
                    "moduleId": "mod_1",
                    "title": "共享工作区任务",
                    "status": "active",
                    "chatSessionId": "sess_child",
                    "createdAt": 2000,
                    "updatedAt": 2000
                },
                "tsk_archived": {
                    "id": "tsk_archived",
                    "moduleId": "mod_1",
                    "title": "已归档任务",
                    "status": "archived",
                    "chatSessionId": "sess_archived",
                    "createdAt": 3000,
                    "updatedAt": 3000
                }
            }
        });
        let sessions = vec![
            json!({
                "id": "sess_ahead",
                "dirId": "dir_1",
                "kind": "chat",
                "cli": "claude",
                "worktreePath": "/tmp/wt-ahead",
                "branch": "multicc/sess_ahead"
            }),
            json!({
                "id": "sess_owner",
                "dirId": "dir_1",
                "kind": "chat",
                "cli": "claude",
                "worktreePath": "/tmp/wt-owner",
                "branch": "multicc/sess_owner"
            }),
            json!({
                "id": "sess_child",
                "dirId": "dir_1",
                "kind": "chat",
                "cli": "claude",
                "workspaceOwnerSessionId": "sess_owner"
            }),
            json!({
                "id": "sess_archived",
                "dirId": "dir_1",
                "kind": "chat",
                "cli": "claude",
                "worktreePath": "/tmp/wt-archived",
                "branch": "multicc/sess_archived"
            }),
        ];
        let directories =
            vec![json!({"id": "dir_1", "name": "MultiCC", "path": dir.to_string_lossy()})];
        let mut store = shared::store(&dir).unwrap();
        let inputs = Inputs::from_snapshot(&dir, board, sessions, directories, &mut store).unwrap();
        let lists = sources::AirLists {
            pins: vec![],
            todos: vec![],
            ignores: vec![],
        };
        let schedules = std::collections::HashMap::new();
        let mut ts_cache = LastMessageTsCache::default();
        let merge_cache = Arc::new(crate::app::session_merge::Cache::default());
        merge_cache.store(
            "sess_ahead",
            &json!({"mergeReady": true, "dirty": false, "ahead": 1, "behind": 4}),
        );
        merge_cache.store(
            "sess_owner",
            &json!({"mergeReady": true, "dirty": true, "ahead": 2, "behind": 0}),
        );
        merge_cache.store(
            "sess_archived",
            &json!({"mergeReady": true, "dirty": false, "ahead": 3, "behind": 0}),
        );

        let no_terminals = std::collections::BTreeMap::new();
        let (snap, _) = project(
            &history_root,
            &mut ts_cache,
            &mut store,
            &inputs,
            &lists,
            &schedules,
            Some(&merge_cache),
            None,
            &no_terminals,
            7000.0,
        )
        .unwrap();
        let tasks = snap["tasks"].as_array().unwrap();
        let ahead = tasks.iter().find(|t| t["id"] == "tsk_ahead").unwrap();
        let owned = tasks.iter().find(|t| t["id"] == "tsk_owned").unwrap();
        let archived = tasks.iter().find(|t| t["id"] == "tsk_archived").unwrap();

        assert_eq!(
            ahead["worktreeChanges"],
            json!({"dirty": false, "ahead": 1.0})
        );
        assert_eq!(
            owned["worktreeChanges"],
            json!({"dirty": true, "ahead": 2.0})
        );
        assert_eq!(archived["worktreeChanges"], Value::Null);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn air_projection_reports_running_and_stopped_terminals_without_false_route_dead() {
        let dir = std::env::temp_dir().join(format!(
            "multicc-air-terminal-state-{}-{}",
            std::process::id(),
            shared::now()
        ));
        let history_root = dir.join("chat_history");
        std::fs::create_dir_all(&history_root).unwrap();
        let mut store = shared::store(&dir).unwrap();
        let board = json!({
            "version": 2,
            "tasks": [],
            "events": [],
            "taskWorkspaces": [],
            "writerLeases": []
        });
        let directories = vec![json!({
            "id": "dir_1",
            "name": "multicc",
            "path": dir.to_string_lossy()
        })];
        let sessions = vec![
            json!({
                "id": "term_running",
                "dirId": "dir_1",
                "kind": "terminal",
                "cli": "claude",
                "provider": "2e7e5d6b-9ed4-472b-9d5f-76c0d30de380",
                "createdAt": "2027-01-01T16:35:46.781Z"
            }),
            json!({
                "id": "term_stopped",
                "dirId": "dir_1",
                "kind": "terminal",
                "cli": "claude",
                "provider": "2e7e5d6b-9ed4-472b-9d5f-76c0d30de380",
                "createdAt": "2027-01-01T16:35:46.781Z"
            }),
        ];
        let inputs = Inputs::from_snapshot(&dir, board, sessions, directories, &mut store).unwrap();
        let lists = sources::AirLists {
            pins: vec![],
            todos: vec![],
            ignores: vec![],
        };
        let schedules = std::collections::HashMap::new();
        let mut ts_cache = LastMessageTsCache::default();
        let mut live_terminals = std::collections::BTreeMap::new();
        live_terminals.insert("term_running".to_owned(), Some(1798821433000));

        let (snap, _) = project(
            &history_root,
            &mut ts_cache,
            &mut store,
            &inputs,
            &lists,
            &schedules,
            None,
            None,
            &live_terminals,
            1798821500000.0,
        )
        .unwrap();
        let terms = snap["sessions"].as_array().unwrap();
        let running = terms.iter().find(|t| t["id"] == "term_running").unwrap();
        let stopped = terms.iter().find(|t| t["id"] == "term_stopped").unwrap();

        assert_eq!(running["state"], json!("running"));
        assert_eq!(running["lastActivityAt"], json!(1798821433000u64));
        assert_eq!(stopped["state"], json!("stopped"));
        assert!(stopped["lastActivityAt"].is_null());

        let _ = std::fs::remove_dir_all(&dir);
    }
}

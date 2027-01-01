use super::{shared, Failure, Inputs, Result};
use crate::{
    app::App,
    ws_chat_native::{first_tasks, lifecycle},
};
use multicc_core::{
    cli_capability, cli_switch,
    employee_store::{self, EmployeeStore},
    js, provider_catalog,
    provider_defaults_store::ProviderDefaultsStore,
    provider_registry, session_create_record, session_records,
    task_domain::{board, clean, text, truth, wire, MAX_TASKS_PER_DIRECTORY},
    task_shell::chat::source_shell_id,
    task_store::TaskStore,
};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::path::Path;

pub(super) fn hash(value: &Value) -> String {
    format!("{:x}", Sha256::digest(wire(value)))
}

pub(super) fn get(store: &mut TaskStore, kind: &str, id: &str) -> Result<Value> {
    Ok(shared::store_call(
        store,
        json!({"op":"get","kind":kind,"id":id}),
    )?)
}

pub(super) fn set(store: &mut TaskStore, kind: &str, id: &str, value: &Value) -> Result<()> {
    shared::store_call(
        store,
        json!({"op":"set","kind":kind,"id":id,"body":value.to_string()}),
    )?;
    Ok(())
}

pub(super) fn transaction<T>(
    store: &mut TaskStore,
    change: impl FnOnce(&mut TaskStore) -> Result<T>,
) -> Result<T> {
    let frame = shared::store_call(store, json!({"op":"begin"}))?;
    match change(store) {
        Ok(result) => {
            shared::store_call(store, json!({"op":"commit","frame":frame}))?;
            Ok(result)
        }
        Err(error) => {
            shared::store_call(store, json!({"op":"rollback","frame":frame}))?;
            Err(error)
        }
    }
}

fn save_identity(store: &mut TaskStore, task: &Value) -> Result<()> {
    let shell = text(&task["ownerShellId"]);
    let id = text(&task["id"]);
    set(store, "task", id, task)?;
    set(
        store,
        "shell",
        shell,
        &json!({
            "id":shell,"sourceSessionId":task["sessionId"],"dirId":task["dirId"],
            "standalone":true,"currentTaskId":id,"defaultTaskId":id,"cursorVersion":0,
            "createdAt":task["createdAt"],
        }),
    )?;
    set(
        store,
        "link",
        &format!("{shell}:{id}"),
        &json!({"shellId":shell,"taskId":id}),
    )
}

fn validate_runtime(runtime: &mut Value) -> Result<()> {
    if !truth(&runtime["cli"]) {
        runtime["cli"] = json!("claude");
    }
    let cli = text(&runtime["cli"]);
    if !cli_switch::SUPPORTED_CHAT_CLIS.contains(&cli)
        || !(runtime["model"].is_null()
            || runtime["model"]
                .as_str()
                .is_some_and(session_create_record::valid_model))
    {
        return Err(Failure::new(
            400,
            "invalid_configuration",
            "Invalid AI configuration",
        ));
    }
    Ok(())
}

fn employee(app: &App, id: &str, runtime: &Value) -> Result<Value> {
    let employees = EmployeeStore::open(&app.data_root.join("employees.sqlite"))
        .map_err(|err| Failure::new(err.status_code(), err.error_code(), err.message()))?;
    let employee = employees
        .get(id)
        .map_err(|err| Failure::new(err.status_code(), err.error_code(), err.message()))?
        .ok_or_else(|| Failure::new(404, "employee_not_found", "员工不存在"))?;
    employee_store::task_policy::task_defaults(&employee, runtime)
        .map_err(|err| Failure::new(err.status_code(), err.error_code(), err.message()))
}

fn planned_record(app: &App, task: &Value, dir: &Value) -> Result<Value> {
    let id = text(&task["sessionId"]);
    let cli = text(&task["runtime"]["cli"]);
    let path = Path::new(text(&dir["path"]));
    if !path.is_absolute()
        || id.is_empty()
        || multicc_core::chat_history_file::safe_stem(id.encode_utf16()) != id
    {
        return Err(Failure::new(409, "directory_not_found", "工作目录无效"));
    }
    let at = session_records::iso_timestamp_now();
    let mut record = task["runtime"].clone();
    let row = record
        .as_object_mut()
        .ok_or_else(|| "invalid task runtime".to_owned())?;
    let mut effective_cli = cli.to_owned();
    if row.get("provider").is_none_or(|value| !truth(value))
        && row
            .get("providerSelection")
            .is_none_or(|value| !truth(value))
        && matches!(cli, "claude" | "claude-exp" | "codex" | "codex-exp")
    {
        if let Some(selection) = crate::app::run_config_presets::build_default_smart_selection(
            &app.data_root,
            &app.home_dir,
            cli,
        ) {
            let target_cli = cli_capability::name_of(cli);
            let primary = selection["candidates"].as_array().and_then(|rows| {
                rows.iter()
                    .find(|candidate| {
                        candidate["cli"]
                            .as_str()
                            .map(cli_capability::name_of)
                            .as_deref()
                            == Some(target_cli.as_str())
                    })
                    .or_else(|| rows.first())
            });
            if let Some(primary) = primary {
                if let Some(pid) = primary["providerId"].as_str().filter(|s| !s.is_empty()) {
                    row.insert("provider".into(), json!(pid));
                }
                if let Some(primary_cli) = primary["cli"].as_str().filter(|s| !s.is_empty()) {
                    let canonical = cli_capability::name_of(primary_cli);
                    if canonical != target_cli {
                        row.insert("cli".into(), json!(canonical));
                        effective_cli = canonical;
                    }
                }
            }
            row.insert("providerSelection".into(), selection);
        } else if let Some(family) = provider_registry::app_type_for_cli(cli) {
            let defaults =
                ProviderDefaultsStore::open(app.data_root.join("provider-defaults.json"));
            defaults.assert_readable().map_err(str::to_owned)?;
            row.insert(
                "provider".into(),
                provider_catalog::normalize_default(
                    &app.data_root,
                    &app.home_dir,
                    family,
                    &js::to_serde(&defaults.get(family)),
                )
                .map_err(str::to_owned)?,
            );
        }
    }
    if cli_capability::is_providerless(&effective_cli) {
        // Providerless lanes never enter provider selection, so a selection
        // (e.g. inherited from another CLI's defaults) is meaningless here.
        // model/effort stay: lanes like agy take their own explicit model.
        row.insert("provider".into(), Value::Null);
        row.insert("providerSelection".into(), Value::Null);
    }
    let defaults = json!({
        "id":id,"dirId":dir["id"],"kind":"chat","cliSessionId":null,"label":task["title"],
        "autoCommit":true,"autoSync":true,"streaming":cli_capability::is_resident(&effective_cli),"autoContinue":true,"createdAt":at,
        "workspaceState":"planned","workspaceBaseCommit":null,"lastWorkAt":at,
        "worktreePath":path.join(".multicc-worktrees").join(id),
        "branch":format!("multicc/{id}"),"workspaceOwnerSessionId":null,
        "taskBoundTaskId":task["id"],
    });
    row.extend(defaults.as_object().unwrap().clone());
    for key in [
        "assigneeEmployeeId",
        "assigneeSnapshot",
        "employeeRoleBinding",
    ] {
        if let Some(value) = task.get(key) {
            row.insert(key.into(), value.clone());
        }
    }
    let active = cli_switch::active_state(
        &record,
        &json!(shared::now()),
        cli_capability::is_providerless(&effective_cli),
        &[],
    )?;
    record["cliStates"][effective_cli.as_str()] = active;
    Ok(record)
}

fn materialize(
    app: &App,
    store: &mut TaskStore,
    task: &mut Value,
    dir: &Value,
    receipt: Option<(&str, &Value)>,
) -> Result<Value> {
    let sid = text(&task["sessionId"]).to_owned();
    let id = text(&task["id"]).to_owned();
    let records = app.session_records()?;
    let key = js::JsString::from(sid.as_str());
    let directory = js::JsString::from(text(&task["dirId"]));
    let planned = planned_record(app, task, dir)?;
    // The identity and its creation receipt are already durable. A retry
    // between these stores reuses the same task and checks the session owner.
    let record = lifecycle::transact_records(
        &records,
        "air.task-materialize",
        std::slice::from_ref(&key),
        std::slice::from_ref(&directory),
        |tables| {
            if tables.directories.get(&directory).is_none() {
                return Err("directory_not_found".into());
            }
            if let Some(row) = tables.sessions.get(&key) {
                let record = js::to_serde(row);
                if record["taskBoundTaskId"] != id || record["dirId"] != task["dirId"] {
                    return Err("execution_identity_conflict".into());
                }
                Ok(record)
            } else {
                tables.sessions.insert(js::from_serde(&planned))?;
                Ok(planned)
            }
        },
    )
    .map_err(|err| match err.as_str() {
        "directory_not_found" | "execution_identity_conflict" => Failure::new(409, &err, &err),
        _ => Failure::from(err),
    })?;
    let mut state = shared::read_board(&app.data_root)?;
    if state["deletedTaskIds"]
        .as_array()
        .is_some_and(|ids| ids.iter().any(|task| task == &id))
    {
        return Err(Failure::new(404, "task_not_found", "任务不存在"));
    }
    first_tasks::index(&app.data_root.join("task_board.json"), &mut state, task)?;
    if task["assigneeEmployeeId"].is_string() {
        let mut card = shared::read_board(&app.data_root)?;
        for field in [
            "assigneeEmployeeId",
            "assigneeSnapshot",
            "employeeRoleBinding",
        ] {
            card["tasks"][&id][field] = task[field].clone();
        }
        shared::persist(&app.data_root, &mut card)?;
    }
    let result = json!({"ok":true,"taskId":id,"sessionId":sid,"shellId":task["ownerShellId"],
        "url":multicc_core::air_routes::resolve_url(&task["id"],&task["dirId"])});
    transaction(store, |store| {
        task["ready"] = json!(true);
        task["baseline"] = Value::Null;
        task.as_object_mut().unwrap().shift_remove("bindingPending");
        set(store, "task", &id, task)?;
        shared::store_call(
            store,
            json!({"op":"rule","action":"roleSnapshot","taskId":id,
            "record":record,"directory":dir}),
        )?;
        store.mark_first_task_indexed(&id, &sid)?;
        if let Some((key, creation)) = receipt {
            let mut creation = creation.clone();
            creation["result"] = result.clone();
            set(store, "task-create", key, &creation)?;
        }
        Ok(())
    })?;
    Ok(result)
}

pub(super) fn create(
    app: &App,
    store: &mut TaskStore,
    inputs: &Inputs,
    body: &Value,
) -> Result<Value> {
    let dir_id = text(&body["dirId"]);
    let client = text(&body["clientMsgId"]);
    let raw_title = text(&body["title"]);
    let title = js::js_trim(raw_title);
    let directory = inputs.directories.iter().find(|row| row["id"] == dir_id);
    if title.is_empty()
        || raw_title.encode_utf16().count() > 120
        || directory.is_none()
        || client.is_empty()
        || client.len() > 160
        || !client
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b))
    {
        return Err(Failure::new(
            400,
            "invalid_input",
            "Directory, title and clientMsgId required",
        ));
    }
    let dir = directory.unwrap();
    let runtime_keys = [
        "cli",
        "model",
        "provider",
        "providerSelection",
        "effort",
        "claudeWorkflow",
        "preferSubtasks",
        "agent",
        "subagent",
        "rolePrompt",
        "rolePresetId",
        "cliAccounts",
        // 新任务创建前点下的升/降档提示随首轮配置一起落到会话记录上。
        "smartTierNudge",
    ];
    let mut runtime = Value::Object(
        runtime_keys
            .into_iter()
            .filter_map(|key| body.get(key).map(|value| (key.into(), value.clone())))
            .collect::<Map<_, _>>(),
    );
    let assignee = js::js_trim(text(&body["assigneeEmployeeId"]));
    if assignee.is_empty() {
        validate_runtime(&mut runtime)?;
    }
    let key = format!("create_{}", &hash(&json!([dir_id, client]))[..40]);
    let fingerprint = hash(&if assignee.is_empty() {
        json!([title, runtime])
    } else {
        json!([title, runtime, assignee])
    });
    let mut receipt = get(store, "task-create", &key)?;
    let mut task = if !receipt.is_null() {
        if receipt["fingerprint"] != fingerprint {
            return Err(Failure::new(
                409,
                "idempotency_conflict",
                "idempotency_conflict",
            ));
        }
        if receipt["result"].is_object() {
            return Ok(receipt["result"].clone());
        }
        get(store, "task", text(&receipt["taskId"]))?
    } else {
        let bundle = if assignee.is_empty() {
            Value::Null
        } else {
            employee(app, assignee, &runtime)?
        };
        if !bundle.is_null() {
            runtime = bundle["runtime"].clone();
        }
        validate_runtime(&mut runtime)?;
        if let Some(selection) = runtime.get("providerSelection").cloned() {
            if multicc_core::run_config_presets::is_official_global_smart_selection(&selection) {
                runtime["providerSelection"] =
                    crate::app::run_config_presets::enrich_official_global_smart_selection(
                        &app.data_root,
                        &app.home_dir,
                        &selection,
                    );
            }
        }
        let digest = hash(&json!(key));
        let id = format!("tsk_{}", &digest[..32]);
        let sid = format!("task-{}", &digest[..32]);
        let shell = source_shell_id(&sid);
        let mut task = json!({"id":id,"dirId":dir_id,"title":title,"sessionId":sid,
            "ownerShellId":shell,"taskFirst":true,"snapshotIds":[],"ready":false,
            "createdAt":shared::now(),"runtime":runtime});
        if !bundle.is_null() {
            task["assigneeEmployeeId"] = json!(assignee);
            task["assigneeSnapshot"] = bundle["snapshot"].clone();
            task["employeeRoleBinding"] = bundle["employeeRoleBinding"].clone();
        }
        receipt = json!({"taskId":id,"fingerprint":fingerprint});
        let inactive = crate::app::task_routes::native::inactive_capacity_ids(&inputs.board);
        transaction(store, |store| {
            let cap = shared::store_call(
                store,
                json!({"op":"rule","action":"directoryCapacity","dirId":dir_id,"excludedTaskIds":inactive}),
            )?;
            if cap == true {
                return Err(Failure::new(
                    409,
                    "task_shell_task_limit",
                    format!("Task limit reached ({MAX_TASKS_PER_DIRECTORY} tasks/project)"),
                ));
            }
            if !get(store, "task", &id)?.is_null() || !get(store, "shell", &shell)?.is_null() {
                return Err(Failure::new(
                    409,
                    "execution_identity_conflict",
                    "execution_identity_conflict",
                ));
            }
            save_identity(store, &task)?;
            set(store, "task-create", &key, &receipt)
        })?;
        task
    };
    if task.is_null() {
        return Err(Failure::new(404, "task_not_found", "任务不存在"));
    }
    materialize(app, store, &mut task, dir, Some((&key, &receipt)))
}

pub(super) fn bind(
    app: &App,
    store: &mut TaskStore,
    inputs: &Inputs,
    id: &str,
) -> Result<Option<Value>> {
    let indexed = board::resolve(&inputs.board, id);
    if indexed.is_null() || indexed["status"] == "archived" || truth(&indexed["deleting"]) {
        return Ok(None);
    }
    let id = text(&indexed["id"]);
    let mut task = get(store, "task", id)?;
    if task["ready"] == true || truth(&indexed["chatSessionId"]) || task["embedded"] == true {
        return Ok(None);
    }
    let dir_id = if truth(&task["dirId"]) {
        task["dirId"].clone()
    } else {
        board::dir(&inputs.board, &indexed)
    };
    let Some(dir) = inputs.directories.iter().find(|dir| dir["id"] == dir_id) else {
        return Ok(None);
    };
    if task.is_null() {
        let sid = format!("task-{}", id.strip_prefix("tsk_").unwrap_or(id));
        let shell = source_shell_id(&sid);
        let history = board::unique(
            indexed["refs"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|reference| reference["sessionId"].clone())
                .filter(truth)
                .collect(),
        );
        let title = clean(&indexed["title"], 120);
        task = json!({"id":id,"dirId":dir_id,"title":title,"sessionId":sid,"ownerShellId":shell,
            "taskFirst":true,"ready":false,"bindingPending":true,"createdAt":indexed["createdAt"],
            "historySessionIds":history,"snapshotIds":[],"runtime":{"cli":"claude"}});
        transaction(store, |store| {
            if !get(store, "shell", &shell)?.is_null() {
                return Err(Failure::new(
                    409,
                    "execution_identity_conflict",
                    "execution_identity_conflict",
                ));
            }
            save_identity(store, &task)
        })?;
    }
    materialize(app, store, &mut task, dir, None).map(Some)
}

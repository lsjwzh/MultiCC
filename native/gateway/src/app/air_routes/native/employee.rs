use super::{
    creation, records_map, shared, store_failure, task_access, text, truth, workspace, App,
    Failure, Inputs, Result,
};
use crate::ws_chat_native::lifecycle;
use multicc_core::{
    employee_store::{self, EmployeeError, EmployeeStore},
    js::string::js_trim,
    task_domain::board,
    task_store::TaskStore,
};
use serde_json::{json, Value};
use std::sync::Arc;

const SESSION_FENCE: &str = "task-employee:session-fence";
const WORKSPACE_FENCE: &str = "task-employee:workspace-fence";
const PROJECTION: &str = "task-employee:air-projection";
const FIELDS: [&str; 4] = [
    "assigneeEmployeeId",
    "assigneeSnapshot",
    "employeeRoleBinding",
    "employeeAssignmentVersion",
];

enum Assignment {
    Unchanged(Value),
    Prepared {
        fence: Value,
        projection: Value,
        replay: bool,
    },
}

fn conflict(code: &str) -> Failure {
    Failure::new(409, code, "任务员工归属已变更或任务正在使用")
}

fn employee_error(error: EmployeeError) -> Failure {
    Failure::new(error.status_code(), error.error_code(), error.message())
}

fn task_missing() -> Failure {
    Failure::new(404, "task_not_found", "任务不存在")
}

fn version(task: &Value) -> Result<u64> {
    if task["employeeAssignmentVersion"].is_null() {
        return Ok(0);
    }
    task["employeeAssignmentVersion"]
        .as_u64()
        .filter(|value| *value < 9_007_199_254_740_991)
        .ok_or_else(|| conflict("invalid_employee_assignment_version"))
}

fn target(body: &Value) -> Result<Value> {
    let raw = &body["assigneeEmployeeId"];
    if raw.is_null() {
        return Ok(Value::Null);
    }
    let id = raw.as_str().map(js_trim).ok_or_else(|| {
        Failure::new(
            400,
            "invalid_employee_input",
            "assigneeEmployeeId 必须为字符串或 null",
        )
    })?;
    if id.is_empty() {
        Ok(Value::Null)
    } else if employee_store::is_valid_employee_id(id) {
        Ok(json!(id))
    } else {
        Err(Failure::new(400, "invalid_employee_input", "无效的员工 ID"))
    }
}

pub(super) async fn assign(app: &Arc<App>, request: Value) -> Result<Value> {
    let id = js_trim(text(&request["taskId"])).to_owned();
    if id.is_empty() {
        return Err(task_missing());
    }
    let target = target(&request["body"])?;
    let owner = app.clone();
    let lookup = id.clone();
    let session = tokio::task::spawn_blocking(move || {
        let mut store = shared::store(&owner.data_root)?;
        let task = creation::get(&mut store, "task", &lookup)?;
        if task.is_null() {
            return Err(task_missing());
        }
        Ok::<_, Failure>(text(&task["sessionId"]).to_owned())
    })
    .await
    .map_err(|error| error.to_string())??;
    if session.is_empty() {
        return Err(conflict("employee_assignment_session_mismatch"));
    }
    let (pause, _) = lifecycle::pause_and_wait(app, &session, lifecycle::PausePolicy::Idle)
        .await
        .map_err(workspace::pause_failure)?;
    workspace::idle(app, &session).await.map_err(|error| {
        if error.status == 409 {
            conflict("task_busy")
        } else {
            error
        }
    })?;
    let owner = app.clone();
    let active = session.clone();
    let expected = request["body"]["expectedVersion"].clone();
    let assignment =
        tokio::task::spawn_blocking(move || update(&owner, &id, &active, &target, &expected))
            .await
            .map_err(|error| error.to_string())??;
    let (response, replay) = match assignment {
        Assignment::Unchanged(response) => (response, true),
        Assignment::Prepared {
            fence,
            projection,
            replay,
        } => {
            let expected = fence.clone();
            let next = projection.clone();
            lifecycle::change_paused(app, &session, &pause, move |current, busy| {
                if busy {
                    return Err("session is still active".into());
                }
                verify_session(&expected, current).map_err(|failure| failure.code)?;
                verify_projection(current, &next["before"], &next["task"])
                    .map_err(|failure| failure.code)?;
                for field in FIELDS {
                    current[field] = next["task"][field].clone();
                }
                Ok(())
            })
            .await
            .map_err(conflict_error)?;
            let owner = app.clone();
            let response =
                tokio::task::spawn_blocking(move || complete(&owner, &fence, &projection))
                    .await
                    .map_err(|error| error.to_string())??;
            (response, replay)
        }
    };
    if response["unchanged"] != true {
        lifecycle::publish(
            app,
            &session,
            json!({"type":"session_updated","sessionId":session,
            "assigneeEmployeeId":response["assigneeEmployeeId"],"assigneeSnapshot":response["assigneeSnapshot"],
            "employeeAssignmentVersion":response["employeeAssignmentVersion"]}),
        );
    }
    if replay {
        Ok(response)
    } else {
        Err(conflict("employee_assignment_version_conflict"))
    }
}

fn update(
    app: &App,
    id: &str,
    session: &str,
    target: &Value,
    expected: &Value,
) -> Result<Assignment> {
    let mut store = shared::store(&app.data_root)?;
    let inputs = Inputs::load(app, &mut store)?;
    let record = inputs.record(&json!(session));
    let card = board::resolve(&inputs.board, id);
    let directory = inputs
        .directories
        .iter()
        .find(|dir| dir["id"] == record["dirId"])
        .ok_or_else(|| Failure::new(404, "directory_not_found", "目录不存在"))?;
    let task = creation::get(&mut store, "task", id)?;
    if task.is_null() || card.is_null() {
        return Err(task_missing());
    }
    let access = task_access(&mut store, &task, &card, &records_map(&inputs))?;
    if access["readOnly"] == true {
        return Err(conflict("task_board_read_only"));
    }
    if task["taskFirst"] != true
        || task["sessionId"] != session
        || record["taskBoundTaskId"] != id
        || card["id"] != id
        || card["chatSessionId"] != session
        || task["dirId"] != record["dirId"]
        || truth(&record["workspaceOwnerSessionId"])
    {
        return Err(conflict("employee_assignment_session_mismatch"));
    }
    if card["status"] == "archived"
        || task["status"] == "archived"
        || truth(&card["deleting"])
        || truth(&task["deleting"])
    {
        return Err(conflict("task_not_writable"));
    }
    let mut directory_store =
        EmployeeStore::open(&app.data_root.join("employees.sqlite")).map_err(employee_error)?;
    let previous = creation::get(&mut store, SESSION_FENCE, session)?;
    if !previous.is_null() {
        if previous["airAssignment"] != true || previous["taskId"] != id {
            return Err(conflict("employee_assignment_pending"));
        }
        let replay = previous["target"] == *target
            && (expected.is_null() || expected.as_u64() == previous["baselineVersion"].as_u64());
        let projection = stage(app, &mut store, &mut directory_store, &previous, directory)?;
        return Ok(Assignment::Prepared {
            fence: previous,
            projection,
            replay,
        });
    }
    let current = version(&task)?;
    if !expected.is_null() && expected.as_u64() != Some(current) {
        return Err(conflict(if expected.as_u64().is_some() {
            "employee_assignment_version_conflict"
        } else {
            "invalid_employee_assignment_version"
        }));
    }
    if task["assigneeEmployeeId"] == *target
        && projections_match(record, &task)?
        && projections_match(&card, &task)?
    {
        let roles = shared::store_call(&mut store, json!({"op":"rule","action":"roleCurrent","taskId":id,"record":record,"directory":directory})).map_err(store_failure)?;
        return Ok(Assignment::Unchanged(response(&task, &roles, true)));
    }
    let token = multicc_core::random_id::random_uuid_v4().map_err(|error| error.to_string())?;
    let fence = creation::transaction(&mut store, |store| {
        if !creation::get(store, SESSION_FENCE, session)?.is_null()
            || creation::get(store, "task", id)? != task
        {
            return Err(conflict("employee_assignment_pending"));
        }
        let binding = creation::get(store, "workspace:binding", session)?;
        let workspace_id = text(&binding["workspaceId"]);
        if !workspace_id.is_empty() {
            let workspace = creation::get(store, "workspace:record", workspace_id)?;
            let lease = creation::get(store, "workspace:lease", workspace_id)?;
            if workspace["ownerId"] != session
                || workspace["dirId"] != record["dirId"]
                || workspace["path"] != record["worktreePath"]
            {
                return Err(conflict("employee_assignment_workspace_mismatch"));
            }
            if matches!(
                text(&lease["state"]),
                "reserved" | "materializing" | "starting" | "running" | "uncertain"
            ) || !creation::get(store, WORKSPACE_FENCE, workspace_id)?.is_null()
            {
                return Err(conflict("task_busy"));
            }
            store
                .writer_lease_assert_empty(&json!({"workspaceId":workspace_id}))
                .map_err(|_| conflict("task_busy"))?;
        }
        let lease = if workspace_id.is_empty()
            && (text(&record["worktreePath"]).is_empty() || text(&record["branch"]).is_empty())
        {
            // A legacy task may have no checkout identity yet. Its session
            // fence still stops input reservation and materialization.
            Value::Null
        } else {
            workspace::reserve(
                store,
                record,
                text(&directory["baseBranch"]),
                "employee-assignment",
            )?
        };
        let workspace_id = text(&lease["workspaceId"]);
        let fence = json!({"airAssignment":true,"taskId":id,"sessionId":session,"workspaceId":lease["workspaceId"],"lease":lease,
            "token":token,"baselineVersion":current,"target":target,
            "dirId":record["dirId"],"worktreePath":record["worktreePath"],"branch":record["branch"]});
        creation::set(store, SESSION_FENCE, session, &fence)?;
        if !workspace_id.is_empty() {
            creation::set(store, WORKSPACE_FENCE, workspace_id, &fence)?;
        }
        Ok(fence)
    })?;
    let projection = stage(app, &mut store, &mut directory_store, &fence, directory)?;
    Ok(Assignment::Prepared {
        fence,
        projection,
        replay: true,
    })
}

fn stage(
    app: &App,
    store: &mut TaskStore,
    employees: &mut EmployeeStore,
    fence: &Value,
    directory: &Value,
) -> Result<Value> {
    let id = text(&fence["taskId"]);
    let session = text(&fence["sessionId"]);
    let token = text(&fence["token"]);
    let prepared = (|| {
        verify_fence(store, fence)?;
        workspace::queue_idle(&app.data_root, session).map_err(|error| {
            if error.status == 409 {
                conflict("task_busy")
            } else {
                error
            }
        })?;
        let barrier = employees
            .assignment_barriers()
            .map_err(employee_error)?
            .into_iter()
            .find(|barrier| barrier.task_id == id);
        match barrier {
            Some(barrier) if barrier.session_id == session && barrier.token == token => (),
            Some(_) => return Err(conflict("employee_assignment_fence_mismatch")),
            None => {
                employees
                    .begin_assignment_barrier(id, session, token, shared::now())
                    .map_err(employee_error)?;
            }
        }
        let staged = creation::get(store, PROJECTION, token)?;
        if !staged.is_null() {
            return Ok(staged);
        }
        let employee = if let Some(target) = fence["target"].as_str() {
            let row = employees
                .get(target)
                .map_err(employee_error)?
                .ok_or_else(|| Failure::new(404, "employee_not_found", "员工不存在"))?;
            employee_store::task_policy::task_defaults(&row, &json!({})).map_err(employee_error)?
        } else {
            Value::Null
        };
        let (rows, _) = shared::records(app)?;
        let record = rows
            .iter()
            .find(|record| record["id"] == session)
            .ok_or_else(task_missing)?;
        verify_session(fence, record)?;
        creation::transaction(store, |store| {
            if creation::get(store, SESSION_FENCE, session)? != *fence {
                return Err(conflict("employee_assignment_pending"));
            }
            let task = creation::get(store, "task", id)?;
            let changed = task["assigneeEmployeeId"] != fence["target"];
            let result = if changed {
                let result = shared::store_call(store, json!({"op":"rule","action":"assignEmployee","taskId":id,"record":record,"directory":directory,
                    "input":{"expectedVersion":fence["baselineVersion"],"assigneeEmployeeId":fence["target"],
                    "assigneeSnapshot":employee["snapshot"],"employeeRoleBinding":employee["employeeRoleBinding"]}})).map_err(store_failure)?;
                shared::store_call(store, json!({"op":"rule","action":"roleSnapshot","taskId":id,"record":record,"directory":directory})).map_err(store_failure)?;
                result
            } else {
                let role = shared::store_call(store, json!({"op":"rule","action":"roleCurrent","taskId":id,"record":record,"directory":directory})).map_err(store_failure)?;
                json!({"task":task,"roleBindings":role})
            };
            let staged =
                json!({"before":task,"task":result["task"],"roleBindings":result["roleBindings"]});
            creation::set(store, PROJECTION, token, &staged)?;
            Ok(staged)
        })
    })();
    let staged = match prepared {
        Ok(row) => row,
        Err(error) => {
            if creation::get(store, PROJECTION, token)?.is_null() {
                employees
                    .finish_assignment_barrier(id, session, token)
                    .map_err(employee_error)?;
                release(store, fence)?;
            }
            return Err(error);
        }
    };
    let task = &staged["task"];
    if creation::get(store, "task", id)? != *task {
        return Err(conflict("employee_assignment_recovery_conflict"));
    }
    Ok(staged)
}

fn complete(app: &App, fence: &Value, staged: &Value) -> Result<Value> {
    let id = text(&fence["taskId"]);
    let session = text(&fence["sessionId"]);
    let token = text(&fence["token"]);
    let task = &staged["task"];
    let mut store = shared::store(&app.data_root)?;
    verify_fence(&mut store, fence)?;
    if creation::get(&mut store, PROJECTION, token)? != *staged
        || creation::get(&mut store, "task", id)? != *task
    {
        return Err(conflict("employee_assignment_recovery_conflict"));
    }
    let mut board = shared::read_board(&app.data_root)?;
    let card = &mut board["tasks"][id];
    if card["id"] != id
        || card["chatSessionId"] != session
        || card["status"] == "archived"
        || card["deleting"] == true
    {
        return Err(conflict("employee_assignment_recovery_conflict"));
    }
    verify_projection(card, &staged["before"], task)?;
    if !projections_match(card, task)? || card["employeeRoleBinding"] != task["employeeRoleBinding"]
    {
        for field in FIELDS {
            card[field] = task[field].clone();
        }
        shared::persist(&app.data_root, &mut board)?;
    }
    let (records, _) = shared::records(app)?;
    let projected = records
        .iter()
        .find(|row| row["id"] == session)
        .ok_or_else(task_missing)?;
    verify_session(fence, projected)?;
    let board = shared::read_board(&app.data_root)?;
    if board["tasks"][id]["chatSessionId"] != session
        || !projections_match(projected, task)?
        || !projections_match(&board["tasks"][id], task)?
    {
        return Err(conflict("employee_assignment_recovery_conflict"));
    }
    EmployeeStore::open(&app.data_root.join("employees.sqlite"))
        .map_err(employee_error)?
        .finish_assignment_barrier(id, session, token)
        .map_err(employee_error)?;
    release(&mut store, fence)?;
    Ok(response(task, &staged["roleBindings"], false))
}

fn release(store: &mut TaskStore, fence: &Value) -> Result<()> {
    creation::transaction(store, |store| {
        let session = text(&fence["sessionId"]);
        let workspace = text(&fence["workspaceId"]);
        verify_fence(store, fence)?;
        if !workspace.is_empty() {
            let lease = &fence["lease"];
            store.workspace_transition(
                &json!({"workspaceId":workspace,"leaseId":lease["id"],"epoch":lease["epoch"],
                "state":"released","now":shared::now(),"fields":{"materializing":false}}),
            )?;
            shared::store_call(
                store,
                json!({"op":"remove","kind":WORKSPACE_FENCE,"id":workspace}),
            )?;
        }
        shared::store_call(
            store,
            json!({"op":"remove","kind":SESSION_FENCE,"id":session}),
        )?;
        shared::store_call(
            store,
            json!({"op":"remove","kind":PROJECTION,"id":fence["token"]}),
        )?;
        Ok(())
    })
}

fn verify_fence(store: &mut TaskStore, fence: &Value) -> Result<()> {
    let session = text(&fence["sessionId"]);
    let workspace = text(&fence["workspaceId"]);
    if creation::get(store, SESSION_FENCE, session)? != *fence {
        return Err(conflict("employee_assignment_fence_mismatch"));
    }
    if !workspace.is_empty() {
        let lease = creation::get(store, "workspace:lease", workspace)?;
        let expected = &fence["lease"];
        if creation::get(store, WORKSPACE_FENCE, workspace)? != *fence
            || lease["state"] != "reserved"
            || lease["id"] != expected["id"]
            || lease["epoch"] != expected["epoch"]
            || lease["generation"] != expected["generation"]
            || lease["sessionId"] != session
        {
            return Err(conflict("employee_assignment_fence_mismatch"));
        }
        store
            .writer_lease_assert_empty(&json!({"workspaceId":workspace}))
            .map_err(|_| conflict("task_busy"))?;
    }
    Ok(())
}

fn conflict_error(error: String) -> Failure {
    if matches!(
        error.as_str(),
        "employee_assignment_session_mismatch"
            | "employee_assignment_recovery_conflict"
            | "session is still active"
    ) {
        conflict(&error)
    } else {
        error.into()
    }
}

fn verify_session(fence: &Value, current: &Value) -> Result<()> {
    if current["id"] != fence["sessionId"]
        || current["taskBoundTaskId"] != fence["taskId"]
        || ["dirId", "worktreePath", "branch"]
            .iter()
            .any(|field| current[*field] != fence[*field])
        || truth(&current["workspaceOwnerSessionId"])
    {
        Err(conflict("employee_assignment_session_mismatch"))
    } else {
        Ok(())
    }
}

fn projections_match(row: &Value, task: &Value) -> Result<bool> {
    Ok(version(row)? == version(task)?
        && row["assigneeEmployeeId"] == task["assigneeEmployeeId"]
        && row["assigneeSnapshot"] == task["assigneeSnapshot"])
}

fn verify_projection(row: &Value, before: &Value, after: &Value) -> Result<()> {
    if projections_match(row, before)? || projections_match(row, after)? {
        Ok(())
    } else {
        Err(conflict("employee_assignment_recovery_conflict"))
    }
}

fn response(task: &Value, roles: &Value, unchanged: bool) -> Value {
    json!({"ok":true,"taskId":task["id"],"sessionId":task["sessionId"],"assigneeEmployeeId":task["assigneeEmployeeId"],
        "assigneeSnapshot":task["assigneeSnapshot"],"employeeAssignmentVersion":task["employeeAssignmentVersion"].as_u64().unwrap_or(0),
        "roleBindings":roles,"unchanged":unchanged})
}

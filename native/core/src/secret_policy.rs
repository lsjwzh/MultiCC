//! Shared, fail-closed session/employee vault policy for local execution.
use crate::{
    employee_store::{db_path_for, is_valid_employee_id, EmployeeStore},
    task_store::TaskStore,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Identity {
    pub valid: bool,
    pub employee_id: Option<String>,
    pub task_id: Option<String>,
}

impl Identity {
    pub fn from_record(record: &Value) -> Option<Self> {
        let mut employee = None;
        for value in [
            &record["employeeId"],
            &record["assigneeEmployeeId"],
            &record["employee"]["id"],
        ] {
            if value.is_null() {
                continue;
            }
            let id = value.as_str().filter(|id| is_valid_employee_id(id))?;
            if employee.is_some_and(|previous| previous != id) {
                return None;
            }
            employee = Some(id);
        }
        let task = match &record["taskBoundTaskId"] {
            Value::Null => None,
            Value::String(id) if id.starts_with("tsk_") && id.len() <= 80 => Some(id.clone()),
            _ => return None,
        };
        Some(Self {
            valid: true,
            employee_id: employee.map(str::to_owned),
            task_id: task,
        })
    }
}

/// None means inherit; Some(list) is the current employee allowlist.
pub fn allowed(
    root: &Path,
    session: &str,
    identity: &Identity,
) -> Result<Option<Vec<String>>, &'static str> {
    if !identity.valid
        || identity
            .employee_id
            .as_deref()
            .is_some_and(|id| !is_valid_employee_id(id))
    {
        return Err("身份无效");
    }
    if let Some(task_id) = identity.task_id.as_deref() {
        let path = root.join("task-shells.sqlite");
        if !path.is_file() {
            return Err("任务身份不可用");
        }
        let mut store = TaskStore::open(path.to_str().ok_or("任务身份不可用")?)
            .map_err(|_| "任务身份不可用")?;
        let task: Value = serde_json::from_str(
            &store
                .run(&json!({"op":"get", "kind":"task", "id":task_id}).to_string())
                .map_err(|_| "任务身份不可用")?,
        )
        .map_err(|_| "任务身份不可用")?;
        if task["id"] != task_id
            || task["sessionId"] != session
            || task["assigneeEmployeeId"] != json!(identity.employee_id)
        {
            return Err("任务员工身份不一致");
        }
    }
    let Some(id) = identity.employee_id.as_deref() else {
        return Ok(None);
    };
    let path = db_path_for(root);
    if !path.is_file() {
        return Err("员工密钥策略不可用");
    }
    let store = EmployeeStore::open(&path).map_err(|_| "员工密钥策略不可用")?;
    let employee = store
        .get(id)
        .map_err(|_| "员工密钥策略不可用")?
        .ok_or("员工不存在")?;
    if employee.archived_at.is_some() {
        return Err("员工已停用");
    }
    match employee.secrets_policy.as_str() {
        "inherit" => Ok(None),
        "allowlist" => Ok(Some(employee.allowed_secrets)),
        _ => Err("员工密钥策略无效"),
    }
}

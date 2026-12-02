//! Task creation freezes the employee SOP; profile edits affect future tasks only.
use super::{EmployeeError, EmployeeRecord};
use serde_json::{json, Value};

pub fn task_defaults(employee: &EmployeeRecord, input: &Value) -> Result<Value, EmployeeError> {
    if employee.archived_at.is_some() {
        return Err(EmployeeError::InvalidInput(
            "已归档员工不能指派新任务".into(),
        ));
    }
    let mut runtime = employee.runtime.as_object().cloned().unwrap_or_default();
    if let Some(values) = input.as_object() {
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
            "rolePrompt",
            "rolePresetId",
        ] {
            if let Some(value) = values.get(key) {
                runtime.insert(key.into(), value.clone());
            }
        }
    }
    if runtime
        .get("cli")
        .is_none_or(|v| v.as_str().is_none_or(str::is_empty))
    {
        runtime.insert("cli".into(), json!("claude"));
    }
    let role = if employee.role_prompt.is_empty() {
        Value::Null
    } else {
        json!({"name": employee.name, "prompt": employee.role_prompt, "employeeId": employee.id, "locked": true})
    };
    Ok(
        json!({"ok":true,"runtime":runtime,"snapshot":employee.snapshot(),"employeeRoleBinding":role}),
    )
}

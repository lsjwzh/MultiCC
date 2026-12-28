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
        // (cli, model, provider, providerSelection, effort, subagent, agent) is one
        // jointly-valid configuration tuple scoped to a CLI namespace: a model or
        // effort from another CLI is meaningless. When the request switches CLI
        // away from the employee's stored CLI, drop the CLI-bound fields unless
        // the request explicitly supplies them (explicit null included, applied
        // by the merge loop below) instead of inheriting the old CLI's values.
        let stored_cli = runtime
            .get("cli")
            .and_then(Value::as_str)
            .filter(|cli| !cli.is_empty())
            .map(str::to_owned);
        let input_cli = values
            .get("cli")
            .and_then(Value::as_str)
            .filter(|cli| !cli.is_empty())
            .map(str::to_owned);
        // The CLI the merged runtime will actually run on: an explicit input
        // cli wins (null/empty/non-string falls back to "claude" below),
        // otherwise the stored cli, otherwise "claude". Stored CLI-bound
        // fields are only valid when they belong to that effective CLI —
        // a missing stored cli leaves orphan model/effort values that must
        // not leak into the effective CLI either.
        let effective_cli = if values.contains_key("cli") {
            input_cli.as_deref().unwrap_or("claude")
        } else {
            stored_cli.as_deref().unwrap_or("claude")
        };
        if stored_cli.as_deref() != Some(effective_cli) {
            for key in [
                "model",
                "provider",
                "providerSelection",
                "effort",
                "claudeWorkflow",
                "agent",
                "subagent",
            ] {
                runtime.remove(key);
            }
        }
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

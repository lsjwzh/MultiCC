//! Idempotent task-shell creation used by legacy schedule migration. A receipt
//! is completed only after the caller has persisted the execution and board.
use super::{
    now,
    rules::{hash, task_access},
    text, Result, TaskStore, MAX_TASKS_PER_DIRECTORY,
};
use serde_json::{json, Value};

impl TaskStore {
    pub fn reserve_schedule_task(
        &mut self,
        directory: &Value,
        client: &str,
        title: &str,
        cli: &str,
    ) -> Result<(String, Value)> {
        self.reserve_standalone_task(directory, client, title, json!({"cli":cli}))
    }

    pub fn reserve_standalone_task(
        &mut self,
        directory: &Value,
        client: &str,
        title: &str,
        runtime: Value,
    ) -> Result<(String, Value)> {
        self.reserve_standalone_employee_task(directory, client, title, runtime, None)
    }

    /// Atomically reserve the employee snapshot with the task identity.
    pub fn reserve_standalone_employee_task(
        &mut self,
        directory: &Value,
        client: &str,
        title: &str,
        runtime: Value,
        employee: Option<Value>,
    ) -> Result<(String, Value)> {
        let key = format!("create_{}", &hash(&json!([directory, client]))[..40]);
        let fingerprint = if let Some(ref employee) = employee {
            hash(&json!([title, runtime, employee["id"]]))
        } else {
            hash(&json!([title, runtime]))
        };
        self.atomic(|store| {
            let receipt = store.get("task-create", &key)?;
            if !receipt.is_null() {
                if receipt["fingerprint"] != fingerprint {
                    return Err("idempotency_conflict".into());
                }
                let task = store.get("task", text(&receipt["taskId"]))?;
                if task.is_null() {
                    return Err("Task not found".into());
                }
                return Ok((key.clone(), task));
            }
            if store.directory_task_count(directory)? >= MAX_TASKS_PER_DIRECTORY {
                return Err(format!("Task limit reached ({MAX_TASKS_PER_DIRECTORY} tasks/project)"));
            }
            let digest = hash(&json!(key));
            let id = format!("tsk_{}", &digest[..32]);
            let session = format!("task-{}", &digest[..32]);
            let shell = crate::task_shell::chat::source_shell_id(&session);
            if !store.get("task", &id)?.is_null() || !store.get("shell", &shell)?.is_null() {
                return Err("execution_identity_conflict".into());
            }
            let mut task = json!({
                "id": id, "dirId": directory, "title": title, "sessionId": session, "ownerShellId": shell,
                "taskFirst": true, "snapshotIds": [], "ready": false, "createdAt": now(), "runtime": runtime
            });
            if let Some(employee) = &employee {
                task["assigneeEmployeeId"] = employee["id"].clone();
                task["assigneeSnapshot"] = employee["snapshot"].clone();
                task["employeeRoleBinding"] = employee["employeeRoleBinding"].clone();
            }
            let shell_record = json!({
                "id": shell, "sourceSessionId": session, "dirId": directory, "standalone": true,
                "currentTaskId": id, "defaultTaskId": id, "cursorVersion": 0, "createdAt": task["createdAt"]
            });
            let link = json!({"shellId": shell, "taskId": id});
            store.set("task", &id, &task.to_string())?;
            store.put("shell", &shell, &shell_record)?;
            store.set("link", &format!("{shell}:{id}"), &link.to_string())?;
            store.put("task-create", &key, &json!({"taskId": id, "fingerprint": fingerprint}))?;
            Ok((key.clone(), task))
        })
    }

    pub fn complete_schedule_task(&mut self, key: &str, record: &Value, dir: &Value) -> Result<()> {
        self.atomic(|store| {
            let mut receipt = store.get("task-create", key)?;
            if receipt["result"].is_object() {
                return Ok(());
            }
            let id = text(&receipt["taskId"]).to_owned();
            let mut task = store.get("task", &id)?;
            if task.is_null() {
                return Err("Task not found".into());
            }
            task["ready"] = true.into();
            task["baseline"] = Value::Null;
            store.set("task", &id, &task.to_string())?;
            store.snapshot_role(&id, &json!({"record":record,"directory":dir}))?;
            store.mark_first_task_indexed(&id, text(&task["sessionId"]))?;
            let url = format!("/air?task={}&dir={}",crate::http_gate::encode_uri_component(&id),
                crate::http_gate::encode_uri_component(text(&task["dirId"])));
            receipt["result"] = json!({
                "ok": true, "taskId": id, "sessionId": task["sessionId"], "shellId": task["ownerShellId"], "url": url
            });
            store.put("task-create", key, &receipt)
        })
    }

    pub fn schedule_summary(&self, id: &str, board: &Value, records: &[Value]) -> Result<Value> {
        let mut task = self.get("task", id)?;
        let lifecycle = &board["tasks"][id];
        if task.is_null() {
            task = lifecycle.clone();
        }
        if task.is_null() {
            return Ok(Value::Null);
        }
        let owner = self.get("shell", text(&task["ownerShellId"]))?;
        let access = task_access(
            &task,
            &owner,
            if lifecycle.is_null() {
                &task
            } else {
                lifecycle
            },
        );
        let session = task["sessionId"]
            .as_str()
            .or(task["chatSessionId"].as_str());
        let record = records.iter().find(|r| r["id"].as_str() == session);
        let mut runtime = task["runtime"].as_object().cloned().unwrap_or_default();
        if let Some(r) = record {
            for key in [
                "cli",
                "provider",
                "model",
                "effort",
                "claudeWorkflow",
                "preferSubtasks",
            ] {
                if let Some(v) = r.get(key) {
                    runtime.insert(key.into(), v.clone());
                }
            }
        }
        // The pinned task's last turn outcome. A schedule receipt only proves the
        // prompt was accepted; callers compare `runStateAt` with the fire time.
        let run_error = if lifecycle["runState"] == "error" {
            record
                .and_then(|r| r["taskState"]["apiError"]["rootCause"].as_str())
                .filter(|reason| !reason.is_empty())
        } else {
            None
        };
        Ok(
            json!({"id":id,"sessionId":record.map(|r|&r["id"]),"title":lifecycle.get("title").unwrap_or(&task["title"]),"status":access["status"],"readOnly":access["readOnly"],"runtime":runtime,
                "runState":lifecycle.get("runState"),"runStateAt":lifecycle.get("runStateAt"),"runError":run_error}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn employee_dispatch_reservation_persists_identity_and_rejects_conflicting_retry() {
        let mut store = TaskStore::open(":memory:").unwrap();
        let employee = json!({"id":"emp_1234567890123456", "snapshot":{"name":"程序员"},
            "employeeRoleBinding":{"employeeId":"emp_1234567890123456", "prompt":"Help"}});
        let runtime = json!({"cli":"codex"});
        let (_, task) = store
            .reserve_standalone_employee_task(
                &json!("dir"),
                "request",
                "咨询",
                runtime.clone(),
                Some(employee.clone()),
            )
            .unwrap();
        assert_eq!(task["assigneeEmployeeId"], employee["id"]);
        assert_eq!(task["assigneeSnapshot"], employee["snapshot"]);
        assert_eq!(task["employeeRoleBinding"], employee["employeeRoleBinding"]);
        let (_, retry) = store
            .reserve_standalone_employee_task(
                &json!("dir"),
                "request",
                "咨询",
                runtime.clone(),
                Some(employee),
            )
            .unwrap();
        assert_eq!(retry["id"], task["id"]);
        assert!(store
            .reserve_standalone_employee_task(
                &json!("dir"),
                "request",
                "咨询",
                runtime,
                Some(json!({"id":"emp_other"}))
            )
            .is_err());
    }

    #[test]
    fn schedule_summary_reports_the_pinned_tasks_last_run_state() {
        let store = TaskStore::open(":memory:").unwrap();
        let board = json!({"tasks":{"tsk_1":{
            "id":"tsk_1","title":"Hourly","status":"active","sessionId":"sess_1",
            "runState":"error","runStateAt":2000
        }}});
        let record =
            json!({"id":"sess_1","taskState":{"apiError":{"rootCause":"upstream refused"}}});
        let summary = store.schedule_summary("tsk_1", &board, &[record]).unwrap();
        assert_eq!(summary["runState"], "error");
        assert_eq!(summary["runStateAt"], 2000);
        assert_eq!(summary["runError"], "upstream refused");

        // A successful or unknown run never carries an error reason.
        let ok = json!({"tasks":{"tsk_1":{
            "id":"tsk_1","title":"Hourly","status":"active",
            "runState":"succeeded","runStateAt":3000,"sessionId":"sess_1"
        }}});
        let record = json!({"id":"sess_1","taskState":{"apiError":{"rootCause":"stale"}}});
        let summary = store.schedule_summary("tsk_1", &ok, &[record]).unwrap();
        assert_eq!(summary["runState"], "succeeded");
        assert!(summary["runError"].is_null());
        assert!(store
            .schedule_summary("tsk_1", &json!({}), &[])
            .unwrap()
            .is_null());
    }
}

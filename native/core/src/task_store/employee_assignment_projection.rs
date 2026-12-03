//! 恢复投影只生成确定的目标值，不写会话、任务板或对外暴露 API。
//! 宿主必须在持有改派栅栏时持久写入这两份目标，校验成功后再确认日志。
use super::{json, rules, text, Result, TaskStore, Value};

fn version(record: &Value) -> Result<u64> {
    match record.get("employeeAssignmentVersion") {
        None | Some(Value::Null) => Ok(0),
        Some(v) => v
            .as_u64()
            .ok_or_else(|| rules::conflict("employee_assignment_recovery_conflict")),
    }
}

fn project(record: &Value, fence: &Value, target: &Value) -> Result<Value> {
    let current = version(record)?;
    let baseline = fence["baselineVersion"]
        .as_u64()
        .ok_or_else(|| rules::conflict("employee_assignment_recovery_conflict"))?;
    let target_version = target["identityVersion"]
        .as_u64()
        .ok_or_else(|| rules::conflict("employee_assignment_recovery_conflict"))?;
    if target_version
        != baseline
            .checked_add(1)
            .ok_or_else(|| rules::conflict("employee_assignment_recovery_conflict"))?
    {
        return Err(rules::conflict("employee_assignment_recovery_conflict"));
    }
    let (expected_id, expected_snapshot) = if current == baseline {
        (&fence["baselineEmployeeId"], &fence["baselineSnapshot"])
    } else if current == target_version {
        (&target["assigneeEmployeeId"], &target["assigneeSnapshot"])
    } else {
        return Err(rules::conflict("employee_assignment_recovery_conflict"));
    };
    if &record["assigneeEmployeeId"] != expected_id
        || &record["assigneeSnapshot"] != expected_snapshot
    {
        return Err(rules::conflict("employee_assignment_recovery_conflict"));
    }
    let mut result = record.clone();
    result["assigneeEmployeeId"] = target["assigneeEmployeeId"].clone();
    result["assigneeSnapshot"] = target["assigneeSnapshot"].clone();
    result["employeeAssignmentVersion"] = json!(target_version);
    Ok(result)
}

impl TaskStore {
    /// 从已提交的任务及恢复日志计算投影。保留 taskRoleEpoch，确保下一轮原有
    /// 角色激活流程先安全关闭旧进程并撤销旧记忆，不能提前伪装成已切换。
    #[allow(dead_code)]
    pub(super) fn employee_assignment_projection(
        &self,
        task_id: &str,
        session_id: &str,
        token: &str,
        session: &Value,
        board: &Value,
    ) -> Result<Value> {
        let fence = self.require_workspace_assignment(task_id, session_id, token)?;
        let task = self.get("task", task_id)?;
        let entry = self.get("task-employee:change", token)?;
        let pending = self.get("task-employee:pending", task_id)?;
        let role = self.get("task-role:binding", task_id)?;
        let snapshot = self.verified_role(text(&entry["roleSnapshotId"]), task_id)?;
        let expected_pending = match text(&entry["state"]) {
            "pending" => pending["id"] == token,
            "complete" => pending.is_null(),
            _ => false,
        };
        if !session.is_object()
            || !board.is_object()
            || task["id"] != task_id
            || task["sessionId"] != session_id
            || session["id"] != session_id
            || session["taskBoundTaskId"] != task_id
            || board["id"] != task_id
            || board["chatSessionId"] != session_id
            || entry["id"] != token
            || entry["taskId"] != task_id
            || entry["sessionId"] != session_id
            || !expected_pending
            || task["employeeAssignmentVersion"] != entry["identityVersion"]
            || task["assigneeEmployeeId"] != entry["assigneeEmployeeId"]
            || task["assigneeSnapshot"] != entry["assigneeSnapshot"]
            || task["employeeRoleBinding"] != entry["employeeRoleBinding"]
            || role["version"] != entry["roleVersion"]
            || snapshot.is_null()
            || snapshot["version"] != role["version"]
            || snapshot["bindings"] != role["bindings"]
        {
            return Err(rules::conflict("employee_assignment_recovery_conflict"));
        }
        Ok(json!({"session":project(session, &fence, &entry)?,
            "board":project(board, &fence, &entry)?,"identityVersion":entry["identityVersion"],
            "roleSnapshotId":entry["roleSnapshotId"]}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::employee_store::EmployeeStore;
    use crate::task_store::employee_assignment::Assignment;

    fn fixture() -> (TaskStore, Value, Value, String) {
        let mut store = TaskStore::open(":memory:").unwrap();
        store
            .put(
                "task",
                "tsk_1",
                &json!({"id":"tsk_1","sessionId":"task-1","taskFirst":true}),
            )
            .unwrap();
        store
            .put(
                "workspace:record",
                "ws_1",
                &json!({"id":"ws_1","ownerId":"task-1","dirId":"d","residency":"resident"}),
            )
            .unwrap();
        store
            .put(
                "workspace:binding",
                "task-1",
                &json!({"sessionId":"task-1","workspaceId":"ws_1"}),
            )
            .unwrap();
        let input = json!({"taskId":"tsk_1","sessionId":"task-1","workspaceId":"ws_1","requestId":"req-1",
            "epoch":"e1","now":1000,"executionLimit":8,"restoreLimit":8,"residentLimit":8});
        let fence = store.begin_workspace_assignment(&input).unwrap();
        let token = fence["fence"]["token"].as_str().unwrap().to_owned();
        let mut employees = EmployeeStore::open_in_memory().unwrap();
        let emp = employees
            .create(&json!({"name":"阿林","rolePrompt":"岗位 SOP"}))
            .unwrap();
        let session = json!({"id":"task-1","taskBoundTaskId":"tsk_1","taskRoleEpoch":"old-role",
            "cliSessionId":"preserve-until-activation","label":"会话"});
        let board = json!({"id":"tsk_1","chatSessionId":"task-1","title":"已有任务"});
        let directory = json!({});
        let change = Assignment {
            task_id: "tsk_1",
            session_id: "task-1",
            request_id: "req-1",
            expected_identity_version: 0,
            expected_role_version: 0,
            employee: Some(&emp),
            record: &session,
            directory: &directory,
        };
        store
            .prepare_employee_assignment_under_fence(&change)
            .unwrap();
        (store, session, board, token)
    }

    #[test]
    fn projects_both_records_idempotently_without_forging_role_activation() {
        let (store, session, board, token) = fixture();
        let first = store
            .employee_assignment_projection("tsk_1", "task-1", &token, &session, &board)
            .unwrap();
        assert_eq!(first["session"]["taskRoleEpoch"], "old-role");
        assert_eq!(
            first["session"]["cliSessionId"],
            "preserve-until-activation"
        );
        assert_eq!(first["session"]["label"], "会话");
        assert_eq!(first["board"]["title"], "已有任务");
        assert_eq!(
            first["session"]["assigneeEmployeeId"],
            first["board"]["assigneeEmployeeId"]
        );
        assert_eq!(first["session"]["employeeAssignmentVersion"], 1);
        let second = store
            .employee_assignment_projection(
                "tsk_1",
                "task-1",
                &token,
                &first["session"],
                &first["board"],
            )
            .unwrap();
        assert_eq!(first, second);
        // 崩溃可能发生在两份记录中间；已经同步的一份可安全重放。
        let partial = store
            .employee_assignment_projection("tsk_1", "task-1", &token, &first["session"], &board)
            .unwrap();
        assert_eq!(first, partial);
    }

    #[test]
    fn refuses_wrong_session_or_stale_and_divergent_state() {
        let (store, session, board, token) = fixture();
        let mut wrong = session.clone();
        wrong["taskBoundTaskId"] = json!("other");
        assert!(store
            .employee_assignment_projection("tsk_1", "task-1", &token, &wrong, &board)
            .is_err());
        wrong = board.clone();
        wrong["employeeAssignmentVersion"] = json!(2);
        assert!(store
            .employee_assignment_projection("tsk_1", "task-1", &token, &session, &wrong)
            .is_err());
        wrong = session.clone();
        wrong["assigneeEmployeeId"] = json!("emp_unexpected");
        assert!(store
            .employee_assignment_projection("tsk_1", "task-1", &token, &wrong, &board)
            .is_err());
        assert!(store
            .employee_assignment_projection("tsk_1", "task-1", "wrong", &session, &board)
            .is_err());
    }
}

//! 任务改派的 workspace 排他栅栏（内部原语，未接外部 API）。
//!
//! 顺序：同库原子占 workspace 并持久化 session 栅栏 → employees.sqlite
//! 设备栅栏 → Task/角色与恢复日志 → 同步会话和任务卡 → 标记日志完成 →
//! 确认设备栅栏已解除 → 同库原子删除 session 栅栏并释放 workspace。
//! 崩溃后不能按超时清除：先证明旧 writer 已停止并释放旧 lease，再以原 token
//! 获取恢复租约、检查日志并完成跨库存恢复。本模块不直接处理其他持久化系统。
use super::{json, rules, text, Result, TaskStore, Value};

const FENCE: &str = "task-employee:session-fence";
const WORKSPACE_FENCE: &str = "task-employee:workspace-fence";
const PENDING: &str = "task-employee:pending";
const CHANGE: &str = "task-employee:change";

fn identity_version(task: &Value) -> Result<u64> {
    match task.get("employeeAssignmentVersion") {
        None | Some(Value::Null) => Ok(0),
        Some(v) => v
            .as_u64()
            .filter(|v| *v < 9_007_199_254_740_991)
            .ok_or_else(|| rules::conflict("invalid_employee_assignment_version")),
    }
}

impl TaskStore {
    /// 租约参数使用现有 workspace_acquire 契约；不可从不可信网络直接调用。
    #[allow(dead_code)]
    pub(super) fn begin_workspace_assignment(&mut self, input: &Value) -> Result<Value> {
        let task_id = text(&input["taskId"]);
        let session_id = text(&input["sessionId"]);
        let workspace_id = text(&input["workspaceId"]);
        let request_id = text(&input["requestId"]);
        if task_id.is_empty()
            || session_id.is_empty()
            || workspace_id.is_empty()
            || request_id.is_empty()
            || request_id.len() > 160
            || !request_id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_.:-".contains(&c))
        {
            return Err(rules::conflict("invalid_employee_assignment"));
        }
        let token = rules::hash(&json!([task_id, request_id]));
        self.atomic(|store| {
            let task = store.get("task", task_id)?;
            if task["id"] != task_id || task["sessionId"] != session_id || task["taskFirst"] != true
                || task["status"] == "archived" || task["deleting"] == true
            { return Err(rules::conflict("employee_assignment_session_mismatch")); }
            if store.get("workspace:binding", session_id)?["workspaceId"] != workspace_id
                || store.get("workspace:record", workspace_id)?["ownerId"] != session_id
            { return Err(rules::conflict("employee_assignment_workspace_mismatch")); }
            if !store.get(PENDING, task_id)?.is_null() || !store.get(FENCE, session_id)?.is_null() {
                return Err(rules::conflict("employee_assignment_pending"));
            }
            // 预留/投递中的收据持有旧角色快照；已接受但标为 queued 的收据也不能
            // 推断已执行。其他 scheduler 持久队列仍须由宿主持栅栏额外核验。
            let receipt_ids = store.ids_where(
                "SELECT id FROM shell_records WHERE kind='receipt' AND task_ref=?1", &[&task_id]
            )?;
            for id in receipt_ids {
                let receipt = store.get("receipt", &id)?;
                match text(&receipt["status"]) {
                    "failed" | "rejected" => {},
                    "accepted" if receipt["decision"] != "queued" => {},
                    _ => return Err(rules::conflict("employee_assignment_receipt_pending")),
                }
            }
            let baseline = identity_version(&task)?;
            let baseline_role = store.get("task-role:binding", task_id)?;
            let mut request = input.clone();
            request["requestId"] = json!(format!("employee-assignment:{token}"));
            let lease = store.workspace_acquire(&request)?;
            let fence = json!({"taskId":task_id,"sessionId":session_id,"workspaceId":workspace_id,
                "token":token,"baselineVersion":baseline,
                "baselineEmployeeId":task["assigneeEmployeeId"],"baselineSnapshot":task["assigneeSnapshot"],
                "baselineEmployeeRole":task["employeeRoleBinding"],"baselineRole":baseline_role,"leaseId":lease["id"],
                "leaseEpoch":lease["epoch"],"leaseGeneration":lease["generation"],"createdAt":input["now"]});
            store.put(FENCE, session_id, &fence)?;
            store.put(WORKSPACE_FENCE, workspace_id, &fence)?;
            Ok(json!({"fence":fence,"lease":lease}))
        })
    }

    /// 崩溃恢复：旧租约仍活跃或旧 writer 未被证明停止时自动拒绝。
    /// 设备栅栏与 TaskStore 日志的核验和恢复由可信调用方完成。
    #[allow(dead_code)]
    pub(super) fn recover_workspace_assignment(
        &mut self,
        input: &Value,
        token: &str,
    ) -> Result<Value> {
        let session = text(&input["sessionId"]);
        self.atomic(|store| {
            let mut fence = store.get(FENCE, session)?;
            if fence.is_null()
                || fence["token"] != token
                || fence["sessionId"] != session
                || fence["workspaceId"] != input["workspaceId"]
            {
                return Err(rules::conflict("employee_assignment_fence_mismatch"));
            }
            let mut request = input.clone();
            request["requestId"] = json!(format!("employee-recovery:{token}"));
            let lease = store.workspace_acquire_inner(&request, Some(token))?;
            fence["leaseId"] = lease["id"].clone();
            fence["leaseEpoch"] = lease["epoch"].clone();
            fence["leaseGeneration"] = lease["generation"].clone();
            store.put(FENCE, session, &fence)?;
            store.put(WORKSPACE_FENCE, text(&fence["workspaceId"]), &fence)?;
            Ok(json!({"fence":fence,"lease":lease}))
        })
    }

    /// 校验内部改派写入持有当前一代排他租约；不能仅凭任务版本写入。
    pub(super) fn require_workspace_assignment(
        &self,
        task_id: &str,
        session: &str,
        token: &str,
    ) -> Result<Value> {
        let fence = self.get(FENCE, session)?;
        let workspace_fence = self.get(WORKSPACE_FENCE, text(&fence["workspaceId"]))?;
        let lease = self.get("workspace:lease", text(&fence["workspaceId"]))?;
        if token.is_empty()
            || fence["taskId"] != task_id
            || fence["sessionId"] != session
            || fence["token"] != token
            || fence != workspace_fence
            || lease["id"] != fence["leaseId"]
            || lease["epoch"] != fence["leaseEpoch"]
            || lease["generation"] != fence["leaseGeneration"]
            || lease["sessionId"] != session
            || lease["state"] != "reserved"
        {
            return Err(rules::conflict("employee_assignment_fence_mismatch"));
        }
        Ok(fence)
    }

    /// 调用前必须已核验并解除 employees.sqlite 栅栏，且会话与任务卡已同步。
    /// 变更未提交时只有任务身份代次未变才能回滚栅栏；已提交时必须是完成态。
    #[allow(dead_code)]
    pub(super) fn finish_workspace_assignment(
        &mut self,
        task_id: &str,
        session: &str,
        token: &str,
        now: u64,
    ) -> Result<()> {
        self.atomic(|store| {
            let fence = store.require_workspace_assignment(task_id, session, token)?;
            if !store.get(PENDING, task_id)?.is_null() {
                return Err(rules::conflict("employee_assignment_pending"));
            }
            let change = store.get(CHANGE, token)?;
            let task = store.get("task", task_id)?;
            if task["id"] != task_id || task["sessionId"] != session {
                return Err(rules::conflict("employee_assignment_recovery_conflict"));
            }
            if change.is_null() {
                if identity_version(&task)? != fence["baselineVersion"].as_u64().unwrap_or(u64::MAX)
                    || task["assigneeEmployeeId"] != fence["baselineEmployeeId"]
                    || task["assigneeSnapshot"] != fence["baselineSnapshot"]
                    || task["employeeRoleBinding"] != fence["baselineEmployeeRole"]
                    || store.get("task-role:binding", task_id)? != fence["baselineRole"]
                {
                    return Err(rules::conflict("employee_assignment_recovery_conflict"));
                }
            } else if change["taskId"] != task_id
                || change["sessionId"] != session
                || change["state"] != "complete"
            {
                return Err(rules::conflict("employee_assignment_recovery_conflict"));
            } else {
                let role = store.get("task-role:binding", task_id)?;
                let snapshot = store.verified_role(text(&change["roleSnapshotId"]), task_id)?;
                if task["employeeAssignmentVersion"] != change["identityVersion"]
                    || task["assigneeEmployeeId"] != change["assigneeEmployeeId"]
                    || task["assigneeSnapshot"] != change["assigneeSnapshot"]
                    || task["employeeRoleBinding"] != change["employeeRoleBinding"]
                    || role["version"] != change["roleVersion"]
                    || snapshot.is_null()
                    || snapshot["version"] != role["version"]
                    || snapshot["bindings"] != role["bindings"]
                {
                    return Err(rules::conflict("employee_assignment_recovery_conflict"));
                }
            }
            store.workspace_transition(
                &json!({"workspaceId":fence["workspaceId"],"leaseId":fence["leaseId"],
                "epoch":fence["leaseEpoch"],"state":"released","now":now,
                "fields":{"materializing":false,"reason":"employee_assignment_complete"}}),
            )?;
            store.remove(FENCE, session)?;
            store.remove(WORKSPACE_FENCE, text(&fence["workspaceId"]))?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::employee_store::EmployeeStore;
    use crate::task_store::employee_assignment::Assignment;

    fn seed(store: &mut TaskStore) -> Value {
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
        json!({"taskId":"tsk_1","sessionId":"task-1","workspaceId":"ws_1", "requestId":"req-1",
            "epoch":"epoch-1","now":1000,"executionLimit":8,"restoreLimit":8,"residentLimit":8})
    }

    fn release(store: &mut TaskStore, lease: &Value) {
        store
            .workspace_transition(
                &json!({"workspaceId":lease["workspaceId"],"leaseId":lease["id"],
            "epoch":lease["epoch"],"state":"released","now":1001}),
            )
            .unwrap();
    }

    #[test]
    fn session_fence_survives_writer_release_and_requires_recovery_token() {
        let mut store = TaskStore::open(":memory:").unwrap();
        let input = seed(&mut store);
        let acquired = store.begin_workspace_assignment(&input).unwrap();
        let token = acquired["fence"]["token"].as_str().unwrap();
        assert_eq!(
            store.workspace_acquire(&input).unwrap_err(),
            "workspace_busy"
        );
        assert_eq!(
            store
                .recover_workspace_assignment(&input, token)
                .unwrap_err(),
            "workspace_busy"
        );
        release(&mut store, &acquired["lease"]);
        // 即使旧租约已经由恢复流程释放，无设备任务也不能绕过持久栅栏。
        assert_eq!(
            store.workspace_acquire(&input).unwrap_err(),
            "workspace_busy"
        );
        let mut alias = input.clone();
        alias["sessionId"] = json!("task-alias");
        assert_eq!(
            store.workspace_acquire(&alias).unwrap_err(),
            "workspace_busy"
        );
        assert!(store
            .recover_workspace_assignment(&input, "old-token")
            .is_err());
        let recovered = store.recover_workspace_assignment(&input, token).unwrap();
        assert!(store
            .require_workspace_assignment("tsk_1", "task-1", token)
            .is_ok());
        assert_ne!(recovered["lease"]["id"], acquired["lease"]["id"]);
        store
            .finish_workspace_assignment("tsk_1", "task-1", token, 1002)
            .unwrap();
        assert!(store.workspace_acquire(&input).is_ok());
    }

    #[test]
    fn guarded_assignment_blocks_unfinished_recovery_and_releases_atomically() {
        let mut store = TaskStore::open(":memory:").unwrap();
        let input = seed(&mut store);
        let mut employees = EmployeeStore::open_in_memory().unwrap();
        let emp = employees.create(&json!({"name":"运营"})).unwrap();
        let record = json!({"id":"task-1","taskBoundTaskId":"tsk_1"});
        let dir = json!({});
        let change = Assignment {
            task_id: "tsk_1",
            session_id: "task-1",
            request_id: "req-1",
            expected_identity_version: 0,
            expected_role_version: 0,
            employee: Some(&emp),
            record: &record,
            directory: &dir,
        };
        assert!(store
            .prepare_employee_assignment_under_fence(&change)
            .is_err());
        let acquired = store.begin_workspace_assignment(&input).unwrap();
        let token = acquired["fence"]["token"].as_str().unwrap();
        let entry = store
            .prepare_employee_assignment_under_fence(&change)
            .unwrap();
        assert_eq!(entry["id"], token);
        assert!(store
            .finish_workspace_assignment("tsk_1", "task-1", token, 1002)
            .unwrap_err()
            .contains("employee_assignment_pending"));
        assert_eq!(
            store.workspace_acquire(&input).unwrap_err(),
            "workspace_busy"
        );
        // 外层必须先同步其他持久化系统；这里仅验证 TaskStore 事务边界。
        store
            .complete_employee_assignment_under_fence("tsk_1", "task-1", token)
            .unwrap();
        assert!(store
            .finish_workspace_assignment("tsk_1", "task-1", "wrong", 1002)
            .is_err());
        store
            .finish_workspace_assignment("tsk_1", "task-1", token, 1002)
            .unwrap();
        assert!(store.get(FENCE, "task-1").unwrap().is_null());
        assert!(store.workspace_acquire(&input).is_ok());
    }

    #[test]
    fn rollback_does_not_remove_fence_when_identity_drifted() {
        let mut store = TaskStore::open(":memory:").unwrap();
        let input = seed(&mut store);
        let acquired = store.begin_workspace_assignment(&input).unwrap();
        let token = acquired["fence"]["token"].as_str().unwrap();
        let mut task = store.get("task", "tsk_1").unwrap();
        task["employeeAssignmentVersion"] = json!(1);
        store.put("task", "tsk_1", &task).unwrap();
        assert!(store
            .finish_workspace_assignment("tsk_1", "task-1", token, 1002)
            .is_err());
        assert_eq!(
            store.workspace_acquire(&input).unwrap_err(),
            "workspace_busy"
        );
        assert_eq!(
            store.get("workspace:lease", "ws_1").unwrap()["state"],
            "reserved"
        );
    }

    #[test]
    fn old_reserved_delivering_and_queued_receipts_prevent_assignment() {
        let mut store = TaskStore::open(":memory:").unwrap();
        let input = seed(&mut store);
        for (status, decision) in [
            ("reserved", "continue"),
            ("delivering", "continue"),
            ("accepted", "queued"),
        ] {
            store
                .put(
                    "receipt",
                    "rcpt_1",
                    &json!({"id":"rcpt_1","taskId":"tsk_1",
                "status":status,"decision":decision}),
                )
                .unwrap();
            assert!(store
                .begin_workspace_assignment(&input)
                .unwrap_err()
                .contains("employee_assignment_receipt_pending"));
            assert!(store.get(FENCE, "task-1").unwrap().is_null());
            assert!(store.get("workspace:lease", "ws_1").unwrap().is_null());
        }
        store
            .put(
                "receipt",
                "rcpt_1",
                &json!({"id":"rcpt_1","taskId":"tsk_1","status":"rejected"}),
            )
            .unwrap();
        assert!(store.begin_workspace_assignment(&input).is_ok());
    }

    #[test]
    fn receipt_reservation_is_blocked_but_existing_retry_stays_idempotent() {
        let mut store = TaskStore::open(":memory:").unwrap();
        let input = seed(&mut store);
        let mut task = store.get("task", "tsk_1").unwrap();
        task["dirId"] = json!("d");
        task["ownerShellId"] = json!("sh_1");
        store.put("task", "tsk_1", &task).unwrap();
        store
            .put(
                "shell",
                "sh_1",
                &json!({"id":"sh_1","sourceSessionId":"task-1",
            "dirId":"d","currentTaskId":"tsk_1","cursorVersion":0,"standalone":true}),
            )
            .unwrap();
        store
            .put(
                "link",
                "sh_1:tsk_1",
                &json!({"shellId":"sh_1","taskId":"tsk_1"}),
            )
            .unwrap();
        store
            .put(
                "receipt",
                "old",
                &json!({"id":"old","taskId":"tsk_1",
            "fingerprint":"same","status":"accepted","decision":"continue"}),
            )
            .unwrap();
        store.begin_workspace_assignment(&input).unwrap();
        let facts = json!({"shellId":"sh_1","sourceSessionId":"task-1","dirId":"d",
            "targetId":"tsk_1","targetSessionId":"task-1","receiptId":"new",
            "fingerprint":"same","state":{"busy":false},"payloadJson":r#"{"intent":"work","text":"继续"}"#});
        assert!(store
            .reserve_receipt(&facts)
            .unwrap_err()
            .contains("employee_assignment_pending"));
        assert!(store.get("receipt", "new").unwrap().is_null());
        let mut retry = facts.clone();
        retry["receiptId"] = json!("old");
        let result = store.reserve_receipt(&retry).unwrap();
        assert_eq!(result["created"], false);
        assert_eq!(result["receipt"]["id"], "old");
    }

    #[test]
    fn persistent_fence_blocks_delivery_after_process_restart() {
        let path = std::env::temp_dir().join(format!(
            "multicc-workspace-assign-{}-{}.sqlite",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let filename = path.to_str().unwrap();
        let input;
        let acquired;
        {
            let mut store = TaskStore::open(filename).unwrap();
            input = seed(&mut store);
            acquired = store.begin_workspace_assignment(&input).unwrap();
        }
        {
            let mut store = TaskStore::open(filename).unwrap();
            let token = acquired["fence"]["token"].as_str().unwrap();
            assert_eq!(
                store.workspace_acquire(&input).unwrap_err(),
                "workspace_busy"
            );
            // 测试模拟现有 writer 恢复已证明停止，才能释放上一代租约。
            release(&mut store, &acquired["lease"]);
            let mut recovery = input.clone();
            recovery["epoch"] = json!("epoch-2");
            store
                .recover_workspace_assignment(&recovery, token)
                .unwrap();
            store
                .finish_workspace_assignment("tsk_1", "task-1", token, 1002)
                .unwrap();
            assert!(store.workspace_acquire(&recovery).is_ok());
        }
        let _ = std::fs::remove_file(path);
    }
}

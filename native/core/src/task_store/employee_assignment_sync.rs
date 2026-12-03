//! 不接生产入口的同步原语。宿主端必须实现同步、持久且带完整旧值 CAS 的写入；
//! 每一步出错时保留 workspace 栅栏，重启后持恢复租约以同一 token 重放。
use super::{json, rules, text, Result, TaskStore, Value};
use crate::employee_store::{EmployeeError, EmployeeStore};

/// 这些回调是同步契约：成功只能在数据持久化之后返回；旧值不匹配必须失败。
/// 宿主必须保证同一次调用期间不会有未受控的进程绕过这些 CAS 更新同一记录。
#[allow(dead_code)]
pub(super) trait AssignmentSyncHost {
    fn read_session(&mut self, id: &str) -> Result<Value>;
    fn read_board_task(&mut self, id: &str) -> Result<Value>;
    fn persist_session(&mut self, before: &Value, after: &Value) -> Result<()>;
    fn persist_board_task(&mut self, before: &Value, after: &Value) -> Result<()>;
}

fn employee_error(e: EmployeeError) -> String {
    rules::fail(e.error_code(), &e.message(), e.status_code())
}

fn matches_target(row: &Value, entry: &Value) -> bool {
    row["employeeAssignmentVersion"] == entry["identityVersion"]
        && row["assigneeEmployeeId"] == entry["assigneeEmployeeId"]
        && row["assigneeSnapshot"] == entry["assigneeSnapshot"]
}

impl TaskStore {
    /// 仅供将来的可信宿主使用；此方法不启动任务，也不从不可信输入接收员工档案。
    /// 前提：已经冻结新的收据、确认 scheduler 无旧排队/在途消息并持有 workspace
    /// 栅栏；不具备持久队列证据时必须拒绝，不得凭内存状态推断安全。
    #[allow(dead_code)]
    pub(super) fn sync_employee_assignment<H: AssignmentSyncHost>(
        &mut self,
        employees: &mut EmployeeStore,
        host: &mut H,
        task_id: &str,
        session_id: &str,
        token: &str,
        now: u64,
    ) -> Result<Value> {
        let entry = self.get("task-employee:change", token)?;
        if entry["id"] != token || entry["taskId"] != task_id || entry["sessionId"] != session_id {
            return Err(rules::conflict("employee_assignment_not_found"));
        }
        let barrier = employees
            .assignment_barriers()
            .map_err(employee_error)?
            .into_iter()
            .find(|b| b.task_id == task_id);
        if barrier
            .as_ref()
            .is_some_and(|b| b.token != token || b.session_id != session_id)
        {
            return Err(rules::conflict("employee_assignment_fence_mismatch"));
        }
        let fence = self.get("task-employee:session-fence", session_id)?;
        if fence.is_null() {
            // 之前已完整收尾：仅在两份数据与完成凭据一致且无残余栅栏时幂等返回。
            let binding = self.get("workspace:binding", session_id)?;
            let workspace_fence = self.get(
                "task-employee:workspace-fence",
                text(&binding["workspaceId"]),
            )?;
            let task = self.get("task", task_id)?;
            let role = self.get("task-role:binding", task_id)?;
            let snapshot = self.verified_role(text(&entry["roleSnapshotId"]), task_id)?;
            let session = host.read_session(session_id)?;
            let board = host.read_board_task(task_id)?;
            if entry["state"] != "complete"
                || barrier.is_some()
                || !workspace_fence.is_null()
                || !self.get("task-employee:pending", task_id)?.is_null()
                || session["id"] != session_id
                || session["taskBoundTaskId"] != task_id
                || board["id"] != task_id
                || board["chatSessionId"] != session_id
                || task["id"] != task_id
                || task["sessionId"] != session_id
                || !matches_target(&task, &entry)
                || task["employeeRoleBinding"] != entry["employeeRoleBinding"]
                || role["version"] != entry["roleVersion"]
                || snapshot.is_null()
                || snapshot["version"] != role["version"]
                || snapshot["bindings"] != role["bindings"]
                || !matches_target(&session, &entry)
                || !matches_target(&board, &entry)
            {
                return Err(rules::conflict("employee_assignment_recovery_conflict"));
            }
            return Ok(json!({"ok":true,"state":"complete","id":token}));
        }
        self.require_workspace_assignment(task_id, session_id, token)?;
        if barrier.is_none() && entry["state"] != "complete" {
            return Err(rules::conflict("employee_assignment_fence_missing"));
        }
        let session = host.read_session(session_id)?;
        let board = host.read_board_task(task_id)?;
        let projection =
            self.employee_assignment_projection(task_id, session_id, token, &session, &board)?;
        if session != projection["session"] {
            host.persist_session(&session, &projection["session"])?;
        }
        if board != projection["board"] {
            host.persist_board_task(&board, &projection["board"])?;
        }
        // 不把写入回调的返回值当作持久化证据；重新读回并复核，部分提交可重放。
        let session = host.read_session(session_id)?;
        let board = host.read_board_task(task_id)?;
        let confirmed =
            self.employee_assignment_projection(task_id, session_id, token, &session, &board)?;
        if session != confirmed["session"] || board != confirmed["board"] {
            return Err(rules::conflict("employee_assignment_recovery_conflict"));
        }
        self.complete_employee_assignment_under_fence(task_id, session_id, token)?;
        if barrier.is_some()
            && !employees
                .finish_assignment_barrier(task_id, session_id, token)
                .map_err(employee_error)?
        {
            return Err(rules::conflict("employee_assignment_fence_missing"));
        }
        self.finish_workspace_assignment(task_id, session_id, token, now)?;
        Ok(json!({"ok":true,"state":"complete","id":token}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task_store::employee_assignment::Assignment;

    struct FakeHost {
        session: Value,
        board: Value,
        fail: u8,
    }
    impl AssignmentSyncHost for FakeHost {
        fn read_session(&mut self, _: &str) -> Result<Value> {
            Ok(self.session.clone())
        }
        fn read_board_task(&mut self, _: &str) -> Result<Value> {
            Ok(self.board.clone())
        }
        fn persist_session(&mut self, before: &Value, after: &Value) -> Result<()> {
            if &self.session != before {
                return Err("session_cas_conflict".into());
            }
            if self.fail == 1 {
                self.fail = 0;
                return Err("session_before_write".into());
            }
            self.session = after.clone();
            if self.fail == 2 {
                self.fail = 0;
                return Err("session_after_write".into());
            }
            Ok(())
        }
        fn persist_board_task(&mut self, before: &Value, after: &Value) -> Result<()> {
            if &self.board != before {
                return Err("board_cas_conflict".into());
            }
            if self.fail == 3 {
                self.fail = 0;
                return Err("board_before_write".into());
            }
            self.board = after.clone();
            if self.fail == 4 {
                self.fail = 0;
                return Err("board_after_write".into());
            }
            Ok(())
        }
    }

    fn fixture(fail: u8) -> (TaskStore, EmployeeStore, FakeHost, String, Value) {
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
        let acquired = store.begin_workspace_assignment(&input).unwrap();
        let token = acquired["fence"]["token"].as_str().unwrap().to_owned();
        let mut employees = EmployeeStore::open_in_memory().unwrap();
        let employee = employees
            .create(&json!({"name":"阿林","rolePrompt":"岗位 SOP"}))
            .unwrap();
        employees
            .begin_assignment_barrier("tsk_1", "task-1", &token, 1000)
            .unwrap();
        let host = FakeHost {
            session: json!({"id":"task-1","taskBoundTaskId":"tsk_1","taskRoleEpoch":"old"}),
            board: json!({"id":"tsk_1","chatSessionId":"task-1"}),
            fail,
        };
        let dir = json!({});
        let change = Assignment {
            task_id: "tsk_1",
            session_id: "task-1",
            request_id: "req-1",
            expected_identity_version: 0,
            expected_role_version: 0,
            employee: Some(&employee),
            record: &host.session,
            directory: &dir,
        };
        store
            .prepare_employee_assignment_under_fence(&change)
            .unwrap();
        (store, employees, host, token, input)
    }

    #[test]
    fn failed_or_ambiguous_writes_remain_fenced_and_retry_idempotently() {
        for failure in 1..=4 {
            let (mut store, mut employees, mut host, token, input) = fixture(failure);
            assert!(store
                .sync_employee_assignment(
                    &mut employees,
                    &mut host,
                    "tsk_1",
                    "task-1",
                    &token,
                    1001
                )
                .is_err());
            assert_eq!(
                store.workspace_acquire(&input).unwrap_err(),
                "workspace_busy"
            );
            assert_eq!(employees.assignment_barriers().unwrap().len(), 1);
            assert_eq!(
                store.get("task-employee:change", &token).unwrap()["state"],
                "pending"
            );
            let done = store
                .sync_employee_assignment(
                    &mut employees,
                    &mut host,
                    "tsk_1",
                    "task-1",
                    &token,
                    1002,
                )
                .unwrap();
            assert_eq!(done["state"], "complete");
            assert_eq!(host.session["taskRoleEpoch"], "old");
            assert_eq!(
                host.session["assigneeEmployeeId"],
                host.board["assigneeEmployeeId"]
            );
            assert!(employees.assignment_barriers().unwrap().is_empty());
            assert!(store
                .get("task-employee:session-fence", "task-1")
                .unwrap()
                .is_null());
            assert_eq!(
                store
                    .sync_employee_assignment(
                        &mut employees,
                        &mut host,
                        "tsk_1",
                        "task-1",
                        &token,
                        1003
                    )
                    .unwrap(),
                done
            );
        }
    }

    #[test]
    fn recovery_handles_log_completion_and_device_release_crash_points() {
        for device_already_released in [false, true] {
            let (mut store, mut employees, mut host, token, _) = fixture(0);
            let p = store
                .employee_assignment_projection(
                    "tsk_1",
                    "task-1",
                    &token,
                    &host.session,
                    &host.board,
                )
                .unwrap();
            host.session = p["session"].clone();
            host.board = p["board"].clone();
            store
                .complete_employee_assignment_under_fence("tsk_1", "task-1", &token)
                .unwrap();
            if device_already_released {
                employees
                    .finish_assignment_barrier("tsk_1", "task-1", &token)
                    .unwrap();
            }
            assert_eq!(
                store
                    .sync_employee_assignment(
                        &mut employees,
                        &mut host,
                        "tsk_1",
                        "task-1",
                        &token,
                        1002
                    )
                    .unwrap()["state"],
                "complete"
            );
            assert!(employees.assignment_barriers().unwrap().is_empty());
        }
    }

    #[test]
    fn missing_or_wrong_device_fence_never_commits_pending_record() {
        let (mut store, mut employees, mut host, token, input) = fixture(0);
        employees
            .finish_assignment_barrier("tsk_1", "task-1", &token)
            .unwrap();
        assert!(store
            .sync_employee_assignment(&mut employees, &mut host, "tsk_1", "task-1", &token, 1001)
            .is_err());
        assert_eq!(
            store.workspace_acquire(&input).unwrap_err(),
            "workspace_busy"
        );
        assert_eq!(
            store.get("task-employee:change", &token).unwrap()["state"],
            "pending"
        );
    }

    #[test]
    fn changed_task_employee_snapshot_or_role_never_releases_the_fence() {
        for key in ["assigneeSnapshot", "employeeRoleBinding"] {
            for after_log_completion in [false, true] {
                let (mut store, mut employees, mut host, token, input) = fixture(0);
                if after_log_completion {
                    let projection = store
                        .employee_assignment_projection(
                            "tsk_1",
                            "task-1",
                            &token,
                            &host.session,
                            &host.board,
                        )
                        .unwrap();
                    host.session = projection["session"].clone();
                    host.board = projection["board"].clone();
                    store
                        .complete_employee_assignment_under_fence("tsk_1", "task-1", &token)
                        .unwrap();
                    employees
                        .finish_assignment_barrier("tsk_1", "task-1", &token)
                        .unwrap();
                }
                let mut task = store.get("task", "tsk_1").unwrap();
                task[key] = json!({"unexpected":true});
                store.put("task", "tsk_1", &task).unwrap();
                let direct = if after_log_completion {
                    store.finish_workspace_assignment("tsk_1", "task-1", &token, 1002)
                } else {
                    store
                        .complete_employee_assignment_under_fence("tsk_1", "task-1", &token)
                        .map(|_| ())
                };
                assert!(direct
                    .unwrap_err()
                    .contains("employee_assignment_recovery_conflict"));
                assert!(store
                    .sync_employee_assignment(
                        &mut employees,
                        &mut host,
                        "tsk_1",
                        "task-1",
                        &token,
                        1002,
                    )
                    .unwrap_err()
                    .contains("employee_assignment_recovery_conflict"));
                assert_eq!(
                    store.workspace_acquire(&input).unwrap_err(),
                    "workspace_busy"
                );
                assert!(!store
                    .get("task-employee:session-fence", "task-1")
                    .unwrap()
                    .is_null());
            }
        }
    }

    #[test]
    fn completed_retry_detects_changed_task_role_or_snapshot() {
        for key in ["assigneeSnapshot", "employeeRoleBinding"] {
            let (mut store, mut employees, mut host, token, _) = fixture(0);
            store
                .sync_employee_assignment(
                    &mut employees,
                    &mut host,
                    "tsk_1",
                    "task-1",
                    &token,
                    1002,
                )
                .unwrap();
            let mut task = store.get("task", "tsk_1").unwrap();
            task[key] = json!({"unexpected":true});
            store.put("task", "tsk_1", &task).unwrap();
            assert!(store
                .sync_employee_assignment(
                    &mut employees,
                    &mut host,
                    "tsk_1",
                    "task-1",
                    &token,
                    1003,
                )
                .unwrap_err()
                .contains("employee_assignment_recovery_conflict"));
        }
    }
}

//! 改派的内部事务原语；尚未接入请求、会话或 admission。
//!
//! 调用方必须持有与投递共用的排他栅栏，并在完成会话/任务卡同步后确认日志。
//! 在启动与再次投递前，调用方必须恢复所有未确认日志。仅本库事务不能替代
//! 这些跨存储保障，故本模块有意不暴露到 `TaskStore::run`。

use super::{json, now, rules, text, Result, TaskStore, Value};
use crate::employee_store::{is_valid_employee_id, task_policy, EmployeeRecord};

const MAX_VERSION: u64 = 9_007_199_254_740_991;
const CHANGE: &str = "task-employee:change";
const PENDING: &str = "task-employee:pending";

/// 服务端采集的任务与角色版本均需参与 CAS。employee 必须由可信仓储读取，
/// 而不是从客户端 JSON 反序列化；持栅栏期间还需防止员工档案并发归档。
#[allow(dead_code)]
pub(super) struct Assignment<'a> {
    pub task_id: &'a str,
    pub session_id: &'a str,
    pub request_id: &'a str,
    pub expected_identity_version: u64,
    pub expected_role_version: u64,
    pub employee: Option<&'a EmployeeRecord>,
    pub record: &'a Value,
    pub directory: &'a Value,
}

fn client_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 160
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.:-".contains(&c))
}

impl TaskStore {
    /// 原子写入 Task 的员工快照、SOP、身份代次、角色绑定及恢复日志。
    /// 不修改会话、设备租约或任务卡，不能单独作为完整改派操作发布。
    #[allow(dead_code)]
    fn prepare_employee_assignment(&mut self, change: &Assignment<'_>) -> Result<Value> {
        if change.task_id.is_empty()
            || change.session_id.is_empty()
            || !client_id(change.request_id)
            || change.expected_identity_version >= MAX_VERSION
            || change.expected_role_version >= MAX_VERSION
        {
            return Err(rules::conflict("invalid_employee_assignment"));
        }
        let employee_id = change.employee.map(|e| e.id.as_str());
        let change_id = rules::hash(&json!([change.task_id, change.request_id]));
        let fingerprint = rules::hash(&json!([
            change.task_id,
            change.session_id,
            change.expected_identity_version,
            change.expected_role_version,
            employee_id
        ]));
        self.atomic(|store| {
            // 已提交的请求必须先于档案校验重放：员工后来归档不应使重试重复提交。
            let previous = store.get(CHANGE, &change_id)?;
            if !previous.is_null() {
                if previous["fingerprint"] != fingerprint {
                    return Err(rules::conflict("idempotency_conflict"));
                }
                return Ok(previous);
            }
            let pending = store.get(PENDING, change.task_id)?;
            if !pending.is_null() {
                return Err(rules::conflict("employee_assignment_pending"));
            }
            let mut task = store.get("task", change.task_id)?;
            if task.is_null() || task["id"] != change.task_id {
                return Err(rules::conflict("task_not_found"));
            }
            if task["status"] == "archived" || task["deleting"] == true {
                return Err(rules::conflict("task_not_writable"));
            }
            // 限定独立任务会话；旧共享会话须在宿主完成迁移后再改派。
            if task["sessionId"] != change.session_id || task["taskFirst"] != true
                || change.record["id"] != change.session_id
                || change.record["taskBoundTaskId"] != change.task_id
            {
                return Err(rules::conflict("employee_assignment_session_mismatch"));
            }
            let version = match task.get("employeeAssignmentVersion") {
                None | Some(Value::Null) => 0,
                Some(value) => value.as_u64().filter(|n| *n < MAX_VERSION)
                    .ok_or_else(|| rules::conflict("invalid_employee_assignment_version"))?,
            };
            if version != change.expected_identity_version {
                return Err(rules::conflict("employee_assignment_version_conflict"));
            }
            let facts = json!({"action":"roleCurrent","taskId":change.task_id,
                "record":change.record,"directory":change.directory});
            let previous_role = store.rule(&facts)?;
            if previous_role["version"].as_u64() != Some(change.expected_role_version) {
                return Err(rules::conflict("role_version_conflict"));
            }
            let bundle = match change.employee {
                Some(employee) if is_valid_employee_id(&employee.id) =>
                    task_policy::task_defaults(employee, &json!({}))
                        .map_err(|e| rules::fail(e.error_code(), &e.message(), e.status_code()))?,
                Some(_) => return Err(rules::conflict("invalid_employee_assignment")),
                None => Value::Null,
            };
            let old_employee = task.get("assigneeEmployeeId").cloned().unwrap_or(Value::Null);
            task["assigneeEmployeeId"] = employee_id.map_or(Value::Null, |id| json!(id));
            task["assigneeSnapshot"] = bundle.get("snapshot").cloned().unwrap_or(Value::Null);
            task["employeeRoleBinding"] = bundle.get("employeeRoleBinding").cloned().unwrap_or(Value::Null);
            task["employeeAssignmentVersion"] = json!(version + 1);
            store.put("task", change.task_id, &task)?;

            // 复用既有角色验证与 CAS；新增的身份版本保证无 SOP 的换人也触发 reset。
            let role = store.rule(&json!({"action":"roleUpdate", "taskId":change.task_id,
                "record":change.record,"directory":change.directory,"now":now(),
                "input":{"expectedVersion":change.expected_role_version,
                    "clientMsgId":format!("employee:{change_id}"),
                    "bindings":previous_role["bindings"]}}))?;
            let role_snapshot = store.rule(&json!({"action":"roleSnapshot", "taskId":change.task_id,
                "record":change.record,"directory":change.directory}))?;
            let entry = json!({"id":change_id,"fingerprint":fingerprint,"taskId":change.task_id,
                "sessionId":change.session_id,"previousEmployeeId":old_employee,
                "assigneeEmployeeId":task["assigneeEmployeeId"],"assigneeSnapshot":task["assigneeSnapshot"],
                "employeeRoleBinding":task["employeeRoleBinding"],
                "identityVersion":version+1,"roleVersion":role["version"],"roleSnapshotId":role_snapshot,
                "state":"pending","createdAt":now()});
            store.put(CHANGE, &change_id, &entry)?;
            store.put(PENDING, change.task_id, &entry)?;
            Ok(entry)
        })
    }

    /// 正式宿主入口必须持有与本次请求对应的 workspace 栅栏与租约。
    #[allow(dead_code)]
    pub(super) fn prepare_employee_assignment_under_fence(
        &mut self,
        change: &Assignment<'_>,
    ) -> Result<Value> {
        let token = rules::hash(&json!([change.task_id, change.request_id]));
        self.atomic(|store| {
            store.require_workspace_assignment(change.task_id, change.session_id, &token)?;
            store.prepare_employee_assignment(change)
        })
    }

    /// 仅在会话及任务卡均持久同步后由可信宿主调用。幂等确认且不允许旧操作
    /// 清除新操作的待恢复记录。
    #[allow(dead_code)]
    fn complete_employee_assignment(&mut self, task_id: &str, change_id: &str) -> Result<Value> {
        self.atomic(|store| {
            let mut entry = store.get(CHANGE, change_id)?;
            if entry.is_null() || entry["taskId"] != task_id {
                return Err(rules::conflict("employee_assignment_not_found"));
            }
            if entry["state"] == "complete" {
                return Ok(entry);
            }
            let pending = store.get(PENDING, task_id)?;
            let task = store.get("task", task_id)?;
            let role = store.get("task-role:binding", task_id)?;
            let snapshot = store.verified_role(text(&entry["roleSnapshotId"]), task_id)?;
            if pending["id"] != change_id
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
            entry["state"] = json!("complete");
            entry["completedAt"] = json!(now());
            store.put(CHANGE, change_id, &entry)?;
            store.remove(PENDING, task_id)?;
            Ok(entry)
        })
    }

    /// 调用方须先完成会话及任务卡持久化，并持有该任务的当前 workspace 栅栏。
    #[allow(dead_code)]
    pub(super) fn complete_employee_assignment_under_fence(
        &mut self,
        task_id: &str,
        session_id: &str,
        token: &str,
    ) -> Result<Value> {
        self.atomic(|store| {
            store.require_workspace_assignment(task_id, session_id, token)?;
            store.complete_employee_assignment(task_id, token)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::employee_store::EmployeeStore;

    fn task(store: &mut TaskStore) {
        store
            .put(
                "task",
                "tsk_1",
                &json!({"id":"tsk_1","sessionId":"task-1",
            "taskFirst":true,"title":"任务","runtime":{}}),
            )
            .unwrap();
    }

    fn employee(prompt: &str) -> EmployeeRecord {
        EmployeeStore::open_in_memory()
            .unwrap()
            .create(&json!({"name":"小林","rolePrompt":prompt}))
            .unwrap()
    }

    fn assignment<'a>(
        emp: Option<&'a EmployeeRecord>,
        record: &'a Value,
        directory: &'a Value,
    ) -> Assignment<'a> {
        Assignment {
            task_id: "tsk_1",
            session_id: "task-1",
            request_id: "req-1",
            expected_identity_version: 0,
            expected_role_version: 0,
            employee: emp,
            record,
            directory,
        }
    }

    #[test]
    fn writes_identity_sop_role_and_pending_as_one_change() {
        let mut store = TaskStore::open(":memory:").unwrap();
        task(&mut store);
        let record = json!({"id":"task-1","taskBoundTaskId":"tsk_1"});
        let directory = json!({});
        let emp = employee("执行岗位 SOP");
        let input = assignment(Some(&emp), &record, &directory);
        let entry = store.prepare_employee_assignment(&input).unwrap();
        let row = store.get("task", "tsk_1").unwrap();
        assert_eq!(row["assigneeEmployeeId"], emp.id);
        assert_eq!(row["employeeRoleBinding"]["prompt"], "执行岗位 SOP");
        assert_eq!(row["employeeAssignmentVersion"], 1);
        let role = store.get("task-role:binding", "tsk_1").unwrap();
        assert_eq!(role["version"], 1);
        assert_eq!(role["bindings"][0]["employeeId"], emp.id);
        assert_eq!(store.get(PENDING, "tsk_1").unwrap(), entry);
        assert_eq!(store.prepare_employee_assignment(&input).unwrap(), entry);
        let mut collision = assignment(Some(&emp), &record, &directory);
        collision.expected_role_version = 1;
        assert!(store
            .prepare_employee_assignment(&collision)
            .unwrap_err()
            .contains("idempotency_conflict"));
        let id = entry["id"].as_str().unwrap();
        let done = store.complete_employee_assignment("tsk_1", id).unwrap();
        assert_eq!(done["state"], "complete");
        assert!(store.get(PENDING, "tsk_1").unwrap().is_null());
        assert_eq!(
            store.complete_employee_assignment("tsk_1", id).unwrap(),
            done
        );
    }

    #[test]
    fn stale_versions_and_binding_limit_roll_back_all_writes() {
        let mut store = TaskStore::open(":memory:").unwrap();
        task(&mut store);
        let record = json!({"id":"task-1","taskBoundTaskId":"tsk_1"});
        let directory = json!({});
        let emp = employee("SOP");
        let mut input = assignment(Some(&emp), &record, &directory);
        input.expected_identity_version = 1;
        assert!(store
            .prepare_employee_assignment(&input)
            .unwrap_err()
            .contains("employee_assignment_version_conflict"));
        input.expected_identity_version = 0;
        input.expected_role_version = 1;
        assert!(store
            .prepare_employee_assignment(&input)
            .unwrap_err()
            .contains("role_version_conflict"));
        input.expected_role_version = 0;
        let custom: Vec<_> = (0..8)
            .map(|i| json!({"name":format!("角色{i}"),"prompt":"细则"}))
            .collect();
        let original = json!({"taskId":"tsk_1","version":0,"bindings":custom});
        store.put("task-role:binding", "tsk_1", &original).unwrap();
        let before = store.get("task", "tsk_1").unwrap();
        assert!(store
            .prepare_employee_assignment(&input)
            .unwrap_err()
            .contains("invalid_role_binding"));
        assert_eq!(store.get("task", "tsk_1").unwrap(), before);
        assert_eq!(store.get("task-role:binding", "tsk_1").unwrap(), original);
        assert!(store.get(PENDING, "tsk_1").unwrap().is_null());
        assert!(store.rows(CHANGE, true).unwrap().is_empty());
    }

    #[test]
    fn archived_employee_mismatched_session_and_stale_recovery_fail_closed() {
        let mut store = TaskStore::open(":memory:").unwrap();
        task(&mut store);
        let record = json!({"id":"task-1","taskBoundTaskId":"tsk_1"});
        let wrong = json!({"id":"task-1","taskBoundTaskId":"tsk_other"});
        let directory = json!({});
        let mut emp = employee("SOP");
        assert!(store
            .prepare_employee_assignment(&assignment(Some(&emp), &wrong, &directory))
            .unwrap_err()
            .contains("employee_assignment_session_mismatch"));
        emp.archived_at = Some(1);
        assert!(store
            .prepare_employee_assignment(&assignment(Some(&emp), &record, &directory))
            .is_err());
        assert!(store.get(PENDING, "tsk_1").unwrap().is_null());
        emp.archived_at = None;
        let entry = store
            .prepare_employee_assignment(&assignment(Some(&emp), &record, &directory))
            .unwrap();
        let mut task = store.get("task", "tsk_1").unwrap();
        task["employeeAssignmentVersion"] = json!(2);
        store.put("task", "tsk_1", &task).unwrap();
        assert!(store
            .complete_employee_assignment("tsk_1", entry["id"].as_str().unwrap())
            .unwrap_err()
            .contains("employee_assignment_recovery_conflict"));
        assert_eq!(store.get(PENDING, "tsk_1").unwrap(), entry);
    }

    #[test]
    fn pending_survives_reopen_and_empty_sop_still_changes_role_epoch() {
        let path = std::env::temp_dir().join(format!(
            "multicc-assignment-{}-{}.sqlite",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let filename = path.to_str().unwrap();
        let record = json!({"id":"task-1","taskBoundTaskId":"tsk_1"});
        let directory = json!({});
        let emp = employee("");
        let entry;
        {
            let mut store = TaskStore::open(filename).unwrap();
            task(&mut store);
            let before = store.rule(&json!({"action":"roleSnapshot","taskId":"tsk_1", "record":record, "directory":directory})).unwrap();
            entry = store
                .prepare_employee_assignment(&assignment(Some(&emp), &record, &directory))
                .unwrap();
            assert_ne!(entry["roleSnapshotId"], before);
        }
        {
            let mut store = TaskStore::open(filename).unwrap();
            assert_eq!(store.get(PENDING, "tsk_1").unwrap(), entry);
            let mut next = assignment(None, &record, &directory);
            next.request_id = "req-2";
            next.expected_identity_version = 1;
            next.expected_role_version = 1;
            assert!(store
                .prepare_employee_assignment(&next)
                .unwrap_err()
                .contains("employee_assignment_pending"));
            store
                .complete_employee_assignment("tsk_1", entry["id"].as_str().unwrap())
                .unwrap();
            let unassigned = store.prepare_employee_assignment(&next).unwrap();
            assert_eq!(unassigned["identityVersion"], 2);
            assert_ne!(unassigned["roleSnapshotId"], entry["roleSnapshotId"]);
            assert!(store
                .complete_employee_assignment("tsk_1", entry["id"].as_str().unwrap())
                .is_ok());
            assert_eq!(store.get(PENDING, "tsk_1").unwrap()["id"], unassigned["id"]);
        }
        let _ = std::fs::remove_file(path);
    }
}

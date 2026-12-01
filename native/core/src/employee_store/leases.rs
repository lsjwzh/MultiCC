//! 持久外部设备租约互斥锁（如 `vmos:FX3Y`、`chrome:9222`、`chrome:iso:gapaw`）：
//! - 按资源名**字典序原子加锁**（全成功或全回滚，防死锁）；
//! - 轮次结束释放；`waiting_user` 时仅保留 `hold_on_waiting = true` 的锁并按 TTL 自动超时回收；
//! - 支持崩溃启动清理与人工一键强制释放。
use super::{
    is_valid_lock_key, EmployeeError, EmployeeStore, ResourceLockSpec, DEFAULT_LOCK_TTL_MINUTES,
    MAX_LOCK_TTL_MINUTES,
};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ResourceLease {
    pub resource_key: String,
    pub task_id: String,
    pub session_id: String,
    pub employee_id: String,
    pub hold_on_waiting: bool,
    pub ttl_ms: i64,
    pub acquired_at: i64,
    pub expires_at: i64,
    pub heartbeat_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LeaseConflict {
    pub resource_key: String,
    pub holder_task_id: String,
    pub holder_session_id: String,
    pub holder_employee_id: String,
    pub expires_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcquireOutcome {
    Acquired(Vec<ResourceLease>),
    Conflict(LeaseConflict),
}

impl EmployeeStore {
    /// 字典序原子获取一组外部设备租约锁。
    /// 任一资源被其他未过期 `task_id` 占用时，事务回滚返回 `Conflict`（绝不部分持锁）。
    pub fn acquire_locks(
        &mut self,
        task_id: &str,
        session_id: &str,
        employee_id: &str,
        specs: &[ResourceLockSpec],
        now_ms: i64,
    ) -> Result<AcquireOutcome, EmployeeError> {
        if specs.is_empty() {
            return Ok(AcquireOutcome::Acquired(Vec::new()));
        }
        // 使用 BTreeMap 按字典序排序并去重，天然防 AB/BA 死锁
        let mut ordered: BTreeMap<&str, &ResourceLockSpec> = BTreeMap::new();
        for spec in specs {
            if !is_valid_lock_key(&spec.key) {
                return Err(EmployeeError::InvalidInput(format!(
                    "设备锁标识非法：{}",
                    spec.key
                )));
            }
            ordered.entry(spec.key.as_str()).or_insert(spec);
        }

        let tx = self
            .conn
            .transaction()
            .map_err(|e| EmployeeError::Storage(e.to_string()))?;

        // 先回收已过期租约
        tx.execute(
            "DELETE FROM employee_resource_leases WHERE expires_at <= ?1",
            params![now_ms],
        )
        .map_err(|e| EmployeeError::Storage(e.to_string()))?;

        // 冲突预检
        for key in ordered.keys() {
            let existing: Option<(String, String, String, i64)> = tx
                .query_row(
                    "SELECT task_id, session_id, employee_id, expires_at
                     FROM employee_resource_leases WHERE resource_key = ?1",
                    params![key],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()
                .map_err(|e| EmployeeError::Storage(e.to_string()))?;
            if let Some((holder_task, holder_session, holder_emp, expires_at)) = existing {
                if holder_task != task_id {
                    return Ok(AcquireOutcome::Conflict(LeaseConflict {
                        resource_key: (*key).to_string(),
                        holder_task_id: holder_task,
                        holder_session_id: holder_session,
                        holder_employee_id: holder_emp,
                        expires_at,
                    }));
                }
            }
        }

        // 全部无冲突，原子写入或续租
        let mut acquired = Vec::with_capacity(ordered.len());
        for (key, spec) in ordered {
            let ttl_min = if spec.ttl_minutes == 0 {
                DEFAULT_LOCK_TTL_MINUTES
            } else {
                spec.ttl_minutes.min(MAX_LOCK_TTL_MINUTES)
            };
            let ttl_ms = (ttl_min as i64) * 60_000;
            let expires_at = now_ms.saturating_add(ttl_ms);
            let hold_int = if spec.hold_on_waiting { 1i64 } else { 0i64 };
            tx.execute(
                "INSERT INTO employee_resource_leases(
                    resource_key, task_id, session_id, employee_id,
                    hold_on_waiting, ttl_ms, acquired_at, expires_at, heartbeat_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?7)
                 ON CONFLICT(resource_key) DO UPDATE SET
                    session_id = excluded.session_id,
                    employee_id = excluded.employee_id,
                    hold_on_waiting = excluded.hold_on_waiting,
                    ttl_ms = excluded.ttl_ms,
                    expires_at = excluded.expires_at,
                    heartbeat_at = excluded.heartbeat_at",
                params![
                    key,
                    task_id,
                    session_id,
                    employee_id,
                    hold_int,
                    ttl_ms,
                    now_ms,
                    expires_at
                ],
            )
            .map_err(|e| EmployeeError::Storage(e.to_string()))?;
            acquired.push(ResourceLease {
                resource_key: key.to_string(),
                task_id: task_id.to_string(),
                session_id: session_id.to_string(),
                employee_id: employee_id.to_string(),
                hold_on_waiting: spec.hold_on_waiting,
                ttl_ms,
                acquired_at: now_ms,
                expires_at,
                heartbeat_at: now_ms,
            });
        }
        tx.commit().map_err(|e| EmployeeError::Storage(e.to_string()))?;
        Ok(AcquireOutcome::Acquired(acquired))
    }

    /// 轮次结束释放任务持有的设备锁。
    /// 若 `is_waiting_user == true`，保留 `hold_on_waiting = 1` 的锁并按其 TTL 刷新超时点，其余立即释放。
    pub fn release_locks_for_task(
        &mut self,
        task_id: &str,
        is_waiting_user: bool,
        now_ms: i64,
    ) -> Result<usize, EmployeeError> {
        let tx = self
            .conn
            .transaction()
            .map_err(|e| EmployeeError::Storage(e.to_string()))?;
        let released = if is_waiting_user {
            let deleted = tx
                .execute(
                    "DELETE FROM employee_resource_leases
                     WHERE task_id = ?1 AND hold_on_waiting = 0",
                    params![task_id],
                )
                .map_err(|e| EmployeeError::Storage(e.to_string()))?;
            tx.execute(
                "UPDATE employee_resource_leases
                 SET expires_at = ?2 + ttl_ms, heartbeat_at = ?2
                 WHERE task_id = ?1 AND hold_on_waiting = 1",
                params![task_id, now_ms],
            )
            .map_err(|e| EmployeeError::Storage(e.to_string()))?;
            deleted
        } else {
            tx.execute(
                "DELETE FROM employee_resource_leases WHERE task_id = ?1",
                params![task_id],
            )
            .map_err(|e| EmployeeError::Storage(e.to_string()))?
        };
        tx.commit().map_err(|e| EmployeeError::Storage(e.to_string()))?;
        Ok(released)
    }

    /// 活跃长轮次续租，防止正常执行超过 TTL 被误回收。
    pub fn heartbeat_locks(&mut self, task_id: &str, now_ms: i64) -> Result<usize, EmployeeError> {
        self.conn
            .execute(
                "UPDATE employee_resource_leases
                 SET expires_at = ?2 + ttl_ms, heartbeat_at = ?2
                 WHERE task_id = ?1",
                params![task_id, now_ms],
            )
            .map_err(|e| EmployeeError::Storage(e.to_string()))
    }

    /// 手动强行释放某员工名下（或指定资源键）的所有租约锁。
    pub fn force_release_for_employee(
        &mut self,
        employee_id: &str,
        resource_key: Option<&str>,
    ) -> Result<usize, EmployeeError> {
        let count = match resource_key.map(str::trim).filter(|s| !s.is_empty()) {
            Some(key) => self
                .conn
                .execute(
                    "DELETE FROM employee_resource_leases
                     WHERE employee_id = ?1 AND resource_key = ?2",
                    params![employee_id, key],
                )
                .map_err(|e| EmployeeError::Storage(e.to_string()))?,
            None => self
                .conn
                .execute(
                    "DELETE FROM employee_resource_leases WHERE employee_id = ?1",
                    params![employee_id],
                )
                .map_err(|e| EmployeeError::Storage(e.to_string()))?,
        };
        Ok(count)
    }

    /// 启动/周期清理过期租约（及可选：释放全部非 `hold_on_waiting` 崩溃僵尸锁）。
    pub fn recover_stale_leases(
        &mut self,
        now_ms: i64,
        drop_non_waiting: bool,
    ) -> Result<usize, EmployeeError> {
        let sql = if drop_non_waiting {
            "DELETE FROM employee_resource_leases WHERE expires_at <= ?1 OR hold_on_waiting = 0"
        } else {
            "DELETE FROM employee_resource_leases WHERE expires_at <= ?1"
        };
        self.conn
            .execute(sql, params![now_ms])
            .map_err(|e| EmployeeError::Storage(e.to_string()))
    }

    pub fn list_active_leases(
        &self,
        employee_id: Option<&str>,
        now_ms: i64,
    ) -> Result<Vec<ResourceLease>, EmployeeError> {
        let mut out = Vec::new();
        if let Some(emp_id) = employee_id.filter(|s| !s.is_empty()) {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT resource_key, task_id, session_id, employee_id,
                            hold_on_waiting, ttl_ms, acquired_at, expires_at, heartbeat_at
                     FROM employee_resource_leases
                     WHERE employee_id = ?1 AND expires_at > ?2
                     ORDER BY resource_key ASC",
                )
                .map_err(|e| EmployeeError::Storage(e.to_string()))?;
            let rows = stmt
                .query_map(params![emp_id, now_ms], Self::row_to_lease)
                .map_err(|e| EmployeeError::Storage(e.to_string()))?;
            for item in rows {
                out.push(item.map_err(|e| EmployeeError::Storage(e.to_string()))?);
            }
        } else {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT resource_key, task_id, session_id, employee_id,
                            hold_on_waiting, ttl_ms, acquired_at, expires_at, heartbeat_at
                     FROM employee_resource_leases
                     WHERE expires_at > ?1
                     ORDER BY resource_key ASC",
                )
                .map_err(|e| EmployeeError::Storage(e.to_string()))?;
            let rows = stmt
                .query_map(params![now_ms], Self::row_to_lease)
                .map_err(|e| EmployeeError::Storage(e.to_string()))?;
            for item in rows {
                out.push(item.map_err(|e| EmployeeError::Storage(e.to_string()))?);
            }
        }
        Ok(out)
    }

    fn row_to_lease(row: &rusqlite::Row<'_>) -> rusqlite::Result<ResourceLease> {
        Ok(ResourceLease {
            resource_key: row.get(0)?,
            task_id: row.get(1)?,
            session_id: row.get(2)?,
            employee_id: row.get(3)?,
            hold_on_waiting: row.get::<_, i64>(4)? != 0,
            ttl_ms: row.get(5)?,
            acquired_at: row.get(6)?,
            expires_at: row.get(7)?,
            heartbeat_at: row.get(8)?,
        })
    }
}

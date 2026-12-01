//! External-device leases follow the same verified writer lifetime as a workspace.
use super::*;
use multicc_core::employee_store::{leases::AcquireOutcome, EmployeeStore};
use std::path::PathBuf;

fn database(p: L<'_>) -> Result<Option<PathBuf>> {
    let file = root(p)?.optional(c"employeesDbFile")?;
    Ok(if file.truthy()? { Some(PathBuf::from(s(file)?)) } else { None })
}
pub(super) fn acquire(p: L<'_>, id: L<'_>, permit: L<'_>) -> Result<()> {
    let record = record(p, id)?;
    let employee_id = record.optional(c"assigneeEmployeeId")?;
    if !employee_id.truthy()? { return Ok(()); }
    let Some(file) = database(p)? else { return Err(fail(p, "employee_store_unavailable")?); };
    let task_id = or(record.optional(c"taskBoundTaskId")?, id)?;
    let result = (|| {
        let mut store = EmployeeStore::open(&file)?;
        let employee = store.get(&s(employee_id).unwrap_or_default())?
            .ok_or_else(|| multicc_core::employee_store::EmployeeError::NotFound("员工档案不存在".into()))?;
        store.acquire_locks(&s(task_id).unwrap_or_default(), &s(id).unwrap_or_default(), &employee.id, &employee.resource_locks, multicc_core::employee_store::now_ms())
    })();
    match result {
        Ok(AcquireOutcome::Acquired(leases)) => {
            if !leases.is_empty() {
                permit.set(c"employeeLockTaskId", task_id)?;
                permit.set(c"employeeLockHeartbeatAt", date_now(p)?)?;
            }
            Ok(())
        }
        Ok(AcquireOutcome::Conflict(conflict)) => {
            let error = failure(p, "employee_resource_busy")?;
            error.set(c"backpressure", flag(p, true)?)?;
            error.set(c"conflict", error.from_value(&multicc_core::js::serde::from_serde(&serde_json::to_value(conflict).unwrap_or_default()))?)?;
            Err(error.throw_error())
        }
        Err(error) => Err(fail(p, error.error_code())?),
    }
}
pub(super) fn release(p: L<'_>, permit: L<'_>, waiting: bool) -> Result<()> {
    let task = permit.optional(c"employeeLockTaskId")?;
    if !task.truthy()? { return Ok(()); }
    if let Some(file) = database(p)? {
        EmployeeStore::open(&file).and_then(|mut store| store.release_locks_for_task(&s(task).unwrap_or_default(), waiting, multicc_core::employee_store::now_ms()))
            .map_err(|error| napi::Error::from_reason(error.error_code()))?;
    }
    permit.set(c"employeeLockTaskId", null(p)?)?;
    Ok(())
}
pub(super) fn heartbeat(p: L<'_>, permit: L<'_>) -> Result<()> {
    let task = permit.optional(c"employeeLockTaskId")?;
    if !task.truthy()? { return Ok(()); }
    let now = date_now(p)?.number()?;
    let last = permit.optional(c"employeeLockHeartbeatAt")?;
    if last.truthy()? && now - last.number()? < 10_000. { return Ok(()); }
    if let Some(file) = database(p)? {
        EmployeeStore::open(&file).and_then(|mut store| store.heartbeat_locks(&s(task).unwrap_or_default(), now as i64))
            .map_err(|error| napi::Error::from_reason(error.error_code()))?;
    }
    permit.set(c"employeeLockHeartbeatAt", num(p, now)?)?;
    Ok(())
}
pub(super) fn recover(p: L<'_>) -> Result<()> {
    if let Some(file) = database(p)?.filter(|file| file.exists()) {
        // A surviving background writer is not disproved by a host restart.
        // Keep its unexpired lease; TTL still bounds crash recovery.
        EmployeeStore::open(&file).and_then(|mut store| store.recover_stale_leases(multicc_core::employee_store::now_ms(), false))
            .map_err(|error| napi::Error::from_reason(error.error_code()))?;
    }
    Ok(())
}

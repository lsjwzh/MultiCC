//! External-device leases follow the same verified writer lifetime as a workspace.
//! SQLite work runs on libuv workers. Each owner is fenced by the workspace lease UUID.
use super::*;
use multicc_core::employee_store::{leases::AcquireOutcome, EmployeeError, EmployeeStore};
use napi::{
    bindgen_prelude::{AsyncTask, ToNapiValue},
    Env, Task,
};
use serde_json::{json, Value};
use std::path::PathBuf;

#[derive(Clone)]
enum Operation {
    Acquire {
        file: PathBuf,
        task: String,
        session: String,
        employee: String,
        owner: String,
    },
    Release {
        file: PathBuf,
        task: String,
        owner: String,
        waiting: bool,
    },
    Heartbeat {
        file: PathBuf,
        task: String,
        owner: String,
        now: i64,
    },
    Recover {
        file: PathBuf,
    },
}
struct Job(Operation);
impl Task for Job {
    type Output = String;
    type JsValue = String;
    fn compute(&mut self) -> Result<String> {
        let run = || -> std::result::Result<Value, EmployeeError> {
            match &self.0 {
                Operation::Acquire {
                    file,
                    task,
                    session,
                    employee,
                    owner,
                } => {
                    let mut store = EmployeeStore::open(file)?;
                    let employee = store
                        .get(employee)?
                        .ok_or_else(|| EmployeeError::NotFound("员工档案不存在".into()))?;
                    match store.acquire_locks_owned(
                        task,
                        session,
                        &employee.id,
                        owner,
                        &employee.resource_locks,
                        multicc_core::employee_store::now_ms(),
                    )? {
                        AcquireOutcome::Acquired(leases) => {
                            Ok(json!({"ok":true,"count":leases.len()}))
                        }
                        AcquireOutcome::Conflict(conflict) => Ok(
                            json!({"ok":false,"code":"employee_resource_busy","conflict":conflict}),
                        ),
                    }
                }
                Operation::Release {
                    file,
                    task,
                    owner,
                    waiting,
                } => {
                    EmployeeStore::open(file)?.release_locks_owned(
                        task,
                        owner,
                        *waiting,
                        multicc_core::employee_store::now_ms(),
                    )?;
                    Ok(json!({"ok":true}))
                }
                Operation::Heartbeat {
                    file,
                    task,
                    owner,
                    now,
                } => {
                    EmployeeStore::open(file)?.heartbeat_locks_owned(task, owner, *now)?;
                    Ok(json!({"ok":true}))
                }
                Operation::Recover { file } => {
                    if file.exists() {
                        EmployeeStore::open(file)?
                            .recover_stale_leases(multicc_core::employee_store::now_ms(), false)?;
                    }
                    Ok(json!({"ok":true}))
                }
            }
        };
        Ok(match run() {
            Ok(v) => v,
            Err(error) => json!({"ok":false,"code":error.error_code()}),
        }
        .to_string())
    }
    fn resolve(&mut self, _: Env, output: String) -> Result<String> {
        Ok(output)
    }
}
fn database(p: L<'_>) -> Result<Option<PathBuf>> {
    let file = root(p)?.optional(c"employeesDbFile")?;
    Ok(if file.truthy()? {
        Some(PathBuf::from(s(file)?))
    } else {
        None
    })
}
fn start<'a>(p: L<'a>, operation: Operation) -> Result<L<'a>> {
    let task = AsyncTask::new(Job(operation));
    Ok(L::from_raw(p.env(), unsafe {
        AsyncTask::to_napi_value(p.env(), task)?
    }))
}
fn result<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let value = json_call(p, c"parse", a[0])?;
    if !value.get(c"ok")?.is_true()? {
        let code = s(value.get(c"code")?)?;
        let error = failure(p, &code)?;
        if matches!(
            code.as_str(),
            "employee_resource_busy" | "employee_assignment_busy"
        ) {
            error.set(c"backpressure", flag(p, true)?)?;
        }
        if value.optional(c"conflict")?.truthy()? {
            error.set(c"conflict", value.get(c"conflict")?)?;
        }
        return Err(error.throw_error());
    }
    Ok(value)
}
fn queued<'a>(p: L<'a>, permit: L<'a>, operation: Operation) -> Result<L<'a>> {
    let previous = or(permit.optional(c"employeeLockTail")?, resolved(undef(p)?)?)?;
    let launch = function(p, "employeeLeaseWorker", 0, 0, move |p, _| {
        start(p, operation.clone())
    })?;
    let pending = call(previous, c"then", &[launch])?;
    let checked = then(pending, p, result)?;
    // The tail always settles so a failed heartbeat cannot prevent release/retry.
    let swallow = function(p, "employeeLeaseTail", 0, 0, |p, _| undef(p))?;
    permit.set(
        c"employeeLockTail",
        call(checked, c"then", &[swallow, swallow])?,
    )?;
    Ok(checked)
}
pub(super) fn acquire<'a>(p: L<'a>, id: L<'a>, permit: L<'a>) -> Result<L<'a>> {
    let session_record = record(p, id)?;
    let employee = session_record.optional(c"assigneeEmployeeId")?;
    if !employee.truthy()? {
        return undef(p);
    }
    let Some(file) = database(p)? else {
        return Err(fail(p, "employee_store_unavailable")?);
    };
    let task = or(session_record.optional(c"taskBoundTaskId")?, id)?;
    let token = permit.get(c"lease")?.optional(c"id")?;
    if !token.truthy()? {
        return Err(fail(p, "employee_lease_unavailable")?);
    }
    permit.set(c"employeeLockAttempted", flag(p, true)?)?;
    let context = fields(
        p,
        &[
            ("p", p),
            ("permit", permit),
            ("task", task),
            ("token", token),
            ("id", id),
            ("employee", employee),
        ],
    )?;
    let job = Operation::Acquire {
        file,
        task: s(task)?,
        session: s(id)?,
        employee: s(employee)?,
        owner: s(token)?,
    };
    let work = queued(p, permit, job)?;
    then(work, context, |context, a| {
        let p = context.get(c"p")?;
        let permit = context.get(c"permit")?;
        if a[0].get(c"count")?.number()? > 0. {
            permit.set(c"employeeLockTaskId", context.get(c"task")?)?;
            permit.set(c"employeeLockOwner", context.get(c"token")?)?;
            permit.set(c"employeeLockHeartbeatAt", date_now(p)?)?;
        }
        // Refuse a changed assignment before handing the workspace to a runner.
        if !record(p, context.get(c"id")?)?
            .optional(c"assigneeEmployeeId")?
            .equals(context.get(c"employee")?)?
        {
            let cleanup = release(p, permit, false)?;
            return then(cleanup, context, |context, _| {
                Err(fail(context, "employee_assignment_changed")?)
            });
        }
        undef(p)
    })
}
pub(super) fn release<'a>(p: L<'a>, permit: L<'a>, waiting: bool) -> Result<L<'a>> {
    let task = permit.optional(c"employeeLockTaskId")?;
    if !task.truthy()? {
        return undef(p);
    }
    let owner = permit.optional(c"employeeLockOwner")?;
    if !owner.truthy()? {
        return Err(fail(p, "employee_lease_unavailable")?);
    }
    let Some(file) = database(p)? else {
        return Err(fail(p, "employee_store_unavailable")?);
    };
    permit.set(c"employeeLockClosing", flag(p, true)?)?;
    let context = fields(p, &[("p", p), ("permit", permit)])?;
    let work = match queued(
        p,
        permit,
        Operation::Release {
            file,
            task: s(task)?,
            owner: s(owner)?,
            waiting,
        },
    ) {
        Ok(work) => work,
        Err(error) => {
            permit.set(c"employeeLockClosing", flag(p, false)?)?;
            return Err(error);
        }
    };
    let done = then(work, context, |context, _| {
        let p = context.get(c"p")?;
        let permit = context.get(c"permit")?;
        permit.set(c"employeeLockTaskId", null(p)?)?;
        permit.set(c"employeeLockOwner", null(p)?)?;
        permit.set(c"employeeLockClosing", flag(p, false)?)?;
        undef(p)
    })?;
    recover(done, context, |context, a| {
        context
            .get(c"permit")?
            .set(c"employeeLockClosing", flag(context, false)?)?;
        Err(a[0].throw_error())
    })
}
pub(super) fn heartbeat<'a>(p: L<'a>, permit: L<'a>) -> Result<L<'a>> {
    let task = permit.optional(c"employeeLockTaskId")?;
    if !task.truthy()? || permit.optional(c"employeeLockClosing")?.truthy()? {
        return undef(p);
    }
    let owner = permit.optional(c"employeeLockOwner")?;
    if !owner.truthy()? {
        return Err(fail(p, "employee_lease_unavailable")?);
    }
    let now = date_now(p)?.number()?;
    let last = permit.optional(c"employeeLockHeartbeatAt")?;
    if last.truthy()? && now - last.number()? < 10_000. {
        return undef(p);
    }
    let Some(file) = database(p)? else {
        return Err(fail(p, "employee_store_unavailable")?);
    };
    permit.set(c"employeeLockHeartbeatAt", num(p, now)?)?;
    queued(
        p,
        permit,
        Operation::Heartbeat {
            file,
            task: s(task)?,
            owner: s(owner)?,
            now: now as i64,
        },
    )
}
pub(super) fn recover_stale<'a>(p: L<'a>) -> Result<L<'a>> {
    let Some(file) = database(p)? else {
        return resolved(undef(p)?);
    };
    then(start(p, Operation::Recover { file })?, p, result)
}

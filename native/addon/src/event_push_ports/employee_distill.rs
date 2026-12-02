use super::util::*;
use multicc_core::employee_store::{distill, is_valid_employee_id, EmployeeStore};
use napi::{
    bindgen_prelude::{AsyncTask, ToNapiValue},
    Env, Task,
};
use std::path::PathBuf;

struct Save {
    db: PathBuf,
    employee_id: String,
    task_id: String,
    segment: String,
    items: Vec<String>,
}

impl Task for Save {
    type Output = ();
    type JsValue = ();

    fn compute(&mut self) -> Result<()> {
        EmployeeStore::open(&self.db)
            .and_then(|mut store| {
                distill::save_pending(
                    &mut store,
                    &self.employee_id,
                    &self.task_id,
                    &self.segment,
                    &self.items,
                )
            })
            .map(|_| ())
            .map_err(|error| napi::Error::from_reason(error.error_code()))
    }

    fn resolve(&mut self, _: Env, _: ()) -> Result<()> {
        Ok(())
    }
}

pub(super) fn enqueue<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let deps = p.get(c"deps")?;
    let db = deps.get(c"employeesDbFile")?;
    if !db.truthy()?
        || !callable(deps.get(c"employeeOfTask")?)?
        || !callable(deps.get(c"getAuxQueue")?)?
    {
        return undef(p);
    }
    let data = a[0].get(c"data")?;
    let task = data.get(c"taskId")?;
    if !s(task)?.starts_with("tsk_") {
        return undef(p);
    }
    let employee = call(deps, c"employeeOfTask", &[task])?;
    if !is_valid_employee_id(&s(employee)?) {
        return undef(p);
    }
    let conclusion = data.get(c"conclusion")?;
    if !conclusion.truthy()? {
        return undef(p);
    }
    let vault = deps.get(c"secretsVault")?;
    let redact = |value| call(vault, c"redactMemoryText", &[value]).and_then(s);
    let goal = s(data.get(c"goal")?)?;
    let goal: String = redact(text(p, &goal)?)?.chars().take(2000).collect();
    let prompt = distill::prompt(&goal, &redact(conclusion)?);
    let queue = call(deps, c"getAuxQueue", &[])?;
    let request = fields(
        p,
        &[
            ("type", text(p, "employee_memory_distill")?),
            ("systemPrompt", text(p, distill::SYSTEM_PROMPT)?),
            ("prompt", text(p, &prompt)?),
        ],
    )?;
    let frame = fields(
        p,
        &[
            ("db", db),
            ("employee", employee),
            ("task", task),
            ("segment", a[1]),
            ("vault", vault),
            ("logger", p.get(c"logger")?),
        ],
    )?;
    let reply = call(queue, c"enqueue", &[request])?;
    let persist = function(frame, "saveEmployeeSuggestions", 1, 1, |p, a| {
        let reply = s(a[0].get(c"text")?)?;
        let vault = p.get(c"vault")?;
        let items = distill::candidates(&reply)
            .into_iter()
            .map(|item| call(vault, c"redactMemoryText", &[text(p, &item)?]).and_then(s))
            .collect::<Result<Vec<_>>>()?;
        if items.is_empty() {
            return undef(p);
        }
        let work = AsyncTask::new(Save {
            db: PathBuf::from(s(p.get(c"db")?)?),
            employee_id: s(p.get(c"employee")?)?,
            task_id: s(p.get(c"task")?)?,
            segment: s(p.get(c"segment")?)?,
            items,
        });
        Ok(L::from_raw(p.env(), unsafe {
            AsyncTask::to_napi_value(p.env(), work)?
        }))
    })?;
    let work = call(reply, c"then", &[persist])?;
    let failed = function(frame, "employeeDistillFailed", 1, 1, |p, _| {
        let logger = p.get(c"logger")?;
        if logger.truthy()? && callable(logger.get(c"warn")?)? {
            call(
                logger,
                c"warn",
                &[
                    text(p, "employee_memory_distill_failed")?,
                    fields(p, &[("taskId", p.get(c"task")?)])?,
                ],
            )?;
        }
        undef(p)
    })?;
    call(work, c"catch", &[failed])?;
    undef(p)
}

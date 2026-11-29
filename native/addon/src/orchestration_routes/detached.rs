use super::*;
fn interval<'a>(v: L<'a>, min: f64, default: f64) -> Result<L<'a>> {
    let n = v.number()?;
    num(v, if n.is_nan() || n == 0. { default } else { n }.max(min))
}
pub(super) fn route<'a>(p: L<'a>, name: &str) -> Result<L<'a>> {
    let d = deps(p)?;
    if name == "run-detached" {
        let b = body(p)?;
        let cmd = p.get(c"command")?;
        let base = call(d, c"cwdForSession", &[p.get(c"session")?])?;
        let cwd = if b.get(c"cwd")?.truthy()? {
            call(d, c"resolveCwd", &[base, string(b.get(c"cwd")?)?])?
        } else {
            base
        };
        let specified = b.get(c"label")?;
        let label = if specified.truthy()? {
            specified
        } else {
            slice(replace(cmd, r"\s+", "g", " ")?, 0., Some(60.))?
        };
        let label = call(label, c"trim", &[])?;
        let daemon = flag(
            p,
            b.get(c"daemon")?.is_true()? || b.get(c"daemon")?.is_string("true")?,
        )?;
        let spec = fields(
            p,
            &[
                ("command", cmd),
                ("cwd", cwd),
                ("label", label),
                ("daemon", daemon),
                ("intervalSec", interval(b.get(c"intervalSec")?, 3., 10.)?),
                ("maxChecks", interval(b.get(c"maxChecks")?, 1., 360.)?),
                (
                    "injectPrefix",
                    or(
                        b.get(c"injectPrefix")?,
                        cat(p, &[text(p, "[后台任务完成] ")?, label])?,
                    )?,
                ),
            ],
        )?;
        let input = fields(
            p,
            &[
                ("sessionId", id(p)?),
                (
                    "idempotencyKey",
                    or(
                        header(p, "Idempotency-Key")?,
                        or(b.get(c"idempotencyKey")?, null(p)?)?,
                    )?,
                ),
                ("spec", spec),
            ],
        )?;
        p.set(
            c"spec",
            pick(spec, &[c"intervalSec", c"maxChecks", c"daemon"])?,
        )?;
        return then(call(runtime(p)?, c"startDetached", &[input])?, p, |p, a| {
            let start = a[0];
            let op = start.get(c"operation")?;
            let task = op.get(c"externalId")?;
            let mut job = start.get(c"state")?;
            if !job.truthy()? {
                job = call(deps(p)?.get(c"detached")?, c"status", &[task])?;
            }
            let spec = p.get(c"spec")?;
            respond(p,200,fields(p,&[("ok",flag(p,true)?),("executionKind",text(p,"detached_process")?),("workerDispatched",flag(p,false)?),("dispatchEndpoint",null(p)?),("note",text(p,"已启动后台 shell 进程；这不会向 worker 会话派活。如需派活，请在发起会话内使用 MultiCC Router MCP 的 route_task 或 dispatch_master。")?),("taskId",task),("waitId",null(p)?),("pid",or(job.optional(c"pid")?,or(op.get(c"pid")?,null(p)?)?)?),("logPath",or(job.optional(c"logPath")?,null(p)?)?),("intervalSec",spec.get(c"intervalSec")?),("maxChecks",spec.get(c"maxChecks")?),("daemon",spec.get(c"daemon")?),("operationId",op.get(c"id")?),("status",op.get(c"status")?),("duplicate",flag(p,start.get(c"idempotent")?.truthy()?)?)])?)
        });
    }
    let q = fields(p, &[("kind", text(p, "detached")?)])?;
    if name == "session-detached" {
        q.set(c"ownerSessionId", id(p)?)?;
        return then(references(p, q)?, p, |p, a| {
            let tasks = array(p)?;
            let detached = deps(p)?.get(c"detached")?;
            a[0].for_each(|op| {
                let job = call(detached, c"status", &[op.get(c"externalId")?])?;
                if job.truthy()? {
                    push(tasks, enrich(job, op)?)?;
                }
                Ok(())
            })?;
            respond(p, 200, fields(p, &[("tasks", tasks)])?)
        });
    }
    let task = param(p, c"taskId")?;
    let job = call(d.get(c"detached")?, c"status", &[task])?;
    if !job.truthy()? {
        return problem(p, 404, "task not found");
    }
    p.set(c"task", task)?;
    p.set(c"job", job)?;
    then(references(p, q)?, p, |p, a| {
        let mut job = p.get(c"job")?;
        a[0].for_each_while(|op| {
            if op.get(c"externalId")?.equals(p.get(c"task")?)? {
                job = enrich(job, op)?;
                Ok(false)
            } else {
                Ok(true)
            }
        })?;
        respond(p, 200, job)
    })
}
fn enrich<'a>(v: L<'a>, op: L<'a>) -> Result<L<'a>> {
    copy(
        v,
        &[
            ("operationId", op.get(c"id")?),
            ("status", op.get(c"status")?),
        ],
    )
}

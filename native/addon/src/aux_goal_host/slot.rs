//! Each task retains its slot until both history entries have been persisted.
use super::*;

fn employee_distill(task: L<'_>) -> Result<bool> {
    task.get(c"type")?.is_string("employee_memory_distill")
}

fn redact_employee<'a>(o: L<'a>, value: L<'a>) -> Result<L<'a>> {
    let vault = d(o)?.optional(c"secretsVault")?;
    if !vault.truthy()?
        || !callable(vault.optional(c"redactMemoryText")?)?
        || value.kind()? != sys::ValueType::napi_string
    {
        return Err(o.type_error("employee memory redaction unavailable"));
    }
    let value = call(vault, c"redactMemoryText", &[value])?;
    if value.kind()? != sys::ValueType::napi_string {
        return Err(o.type_error("employee memory redaction unavailable"));
    }
    Ok(value)
}
pub(super) fn http<'a>(o: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let task = a[0];
    let target = a[1];
    let mut model = o.get(c"config")?.get(c"model")?;
    if !model.truthy()? {
        model = target.get(c"model")?
    }
    if !model.truthy()? {
        model = target.get(c"modelOptions")?.optional(c"0")?
    }
    let payload = fields(
        o,
        &[
            ("target", target),
            ("model", or(model, text(o, "")?)?),
            ("prompt", task.get(c"prompt")?),
            ("systemPrompt", task.get(c"systemPrompt")?),
            (
                "timeoutMs",
                or(task.get(c"meta")?.optional(c"timeout")?, o.get(c"timeout")?)?,
            ),
        ],
    )?;
    d(o)?.get(c"executeAuxHttp")?.call_plain(&[payload])
}
pub(super) fn execute<'a>(o: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let queue = q(o)?;
    if employee_distill(a[0])? {
        let clean = o.catch(|| {
            let task = a[0];
            let prompt = redact_employee(o, task.get(c"prompt")?)?;
            let system = task.optional(c"systemPrompt")?;
            let clean_system = if system.nullish()? {
                None
            } else {
                Some(redact_employee(o, system)?)
            };
            task.set(c"prompt", prompt)?;
            if let Some(system) = clean_system {
                task.set(c"systemPrompt", system)?;
            }
            Ok(())
        })?;
        if clean.is_none() {
            return call(
                o.global()?.get(c"Promise")?,
                c"reject",
                &[error_value(o, "employee memory redaction unavailable")?],
            );
        }
    }
    let target = match call(queue, c"resolveHttpTarget", &[]) {
        Ok(v) => v,
        Err(e) => {
            let cause = caught_value(o, e)?;
            return call(o.global()?.get(c"Promise")?, c"reject", &[cause]);
        }
    };
    a[0].set(c"_transport", text(o, "directHttp")?)?;
    a[0].set(c"_wireApi", target.get(c"wireApi")?)?;
    call(queue, c"executeHttp", &[a[0], target])
}
fn append<'a>(ctx: L<'a>, msg: L<'a>) -> Result<L<'a>> {
    let o = ctx.get(c"owner")?;
    let task = ctx.get(c"task")?;
    msg.set(c"protocol", o.get(c"config")?.get(c"protocol")?)?;
    msg.set(c"wireApi", or(task.get(c"_wireApi")?, null(o)?)?)?;
    msg.set(c"transport", text(o, "directHttp")?)?;
    d(o)?
        .get(c"appendChatMessage")?
        .call_plain(&[text(o, AUX)?, msg])
}
fn persist(ctx: L<'_>) -> Result<L<'_>> {
    let task = ctx.get(c"task")?;
    let first = fields(
        ctx,
        &[
            ("role", text(ctx, "user")?),
            (
                "content",
                if employee_distill(task)? {
                    text(ctx, "[员工结单经验处理]")?
                } else {
                    task.get(c"prompt")?
                },
            ),
            ("ts", task.get(c"ts")?),
            ("taskType", task.get(c"type")?),
            ("taskId", task.get(c"id")?),
            ("meta", task.get(c"meta")?),
        ],
    )?;
    let next = then(append(ctx, first)?, ctx, |ctx, _| {
        let failed = ctx.get(c"failed")?.truthy()?;
        let task = ctx.get(c"task")?;
        let content = if failed {
            cat(ctx, &[text(ctx, "[ERROR] ")?, ctx.get(c"public")?])?
        } else {
            ctx.get(c"value")?
        };
        let msg = fields(
            ctx,
            &[
                ("role", text(ctx, "assistant")?),
                ("content", content),
                ("ts", date_now(ctx)?),
                ("taskId", task.get(c"id")?),
                ("durationMs", ctx.get(c"duration")?),
            ],
        )?;
        if failed {
            msg.set(c"error", flag(ctx, true)?)?
        }
        msg.set(c"cancelled", task.get(c"cancelled")?)?;
        let o = ctx.get(c"owner")?;
        msg.set(c"protocol", o.get(c"config")?.get(c"protocol")?)?;
        msg.set(c"wireApi", or(task.get(c"_wireApi")?, null(o)?)?)?;
        msg.set(c"transport", text(o, "directHttp")?)?;
        msg.set(c"enqueuedAt", task.get(c"ts")?)?;
        msg.set(c"startedAt", ctx.get(c"start")?)?;
        msg.set(
            c"queueMs",
            num(
                ctx,
                ctx.get(c"start")?.number()? - task.get(c"ts")?.number()?,
            )?,
        )?;
        if failed {
            let decision = ctx.get(c"failure")?.optional(c"decision")?;
            let api = if decision.truthy()? {
                let e = decision.get(c"error")?;
                let api = pick(
                    e,
                    &[
                        c"category",
                        c"provider",
                        c"code",
                        c"httpStatus",
                        c"retryable",
                    ],
                )?;
                api.set(c"action", decision.get(c"action")?)?;
                api.set(c"retryAfterMs", e.get(c"retryAfterMs")?)?;
                api
            } else {
                undef(ctx)?
            };
            msg.set(c"apiError", api)?;
        }
        d(o)?
            .get(c"appendChatMessage")?
            .call_plain(&[text(o, AUX)?, msg])
    })?;
    then(next, ctx, settle)
}
fn settle<'a>(ctx: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let task = ctx.get(c"task")?;
    let o = ctx.get(c"owner")?;
    let queue = q(o)?;
    let cancelled = task.get(c"cancelled")?.truthy()?;
    let failed = ctx.get(c"failed")?.truthy()?;
    let payload = fields(
        ctx,
        &[
            ("type", text(ctx, "aux_event")?),
            (
                "status",
                text(
                    ctx,
                    if failed && !cancelled {
                        "error"
                    } else {
                        "done"
                    },
                )?,
            ),
            ("task", pick(task, &[c"id", c"type"])?),
        ],
    )?;
    if !failed {
        payload.set(c"result", ctx.get(c"value")?)?
    } else if !cancelled {
        payload.set(c"error", ctx.get(c"public")?)?
    }
    payload.set(c"durationMs", ctx.get(c"duration")?)?;
    if !failed || cancelled {
        payload.set(c"cancelled", flag(ctx, cancelled)?)?;
    }
    if cancelled {
        call(
            task,
            c"reject",
            &[fields(ctx, &[("cancelled", flag(ctx, true)?)])?],
        )?;
    } else if failed {
        call(task, c"reject", &[ctx.get(c"error")?])?;
    } else {
        call(queue, c"recordSuccess", &[])?;
        call(
            task,
            c"resolve",
            &[fields(
                ctx,
                &[
                    ("text", ctx.get(c"value")?),
                    ("cancelled", flag(ctx, false)?),
                ],
            )?],
        )?;
    }
    call(queue, c"broadcast", &[payload])?;
    if failed && !cancelled {
        call(
            o.get(c"logger")?,
            c"error",
            &[
                cat(
                    ctx,
                    &[
                        text(ctx, "[multicc/aux] Task ")?,
                        task.get(c"id")?,
                        text(ctx, " failed:")?,
                    ],
                )?,
                ctx.get(c"public")?,
            ],
        )?;
    }
    release(ctx)?;
    undef(o)
}
fn release(ctx: L<'_>) -> Result<L<'_>> {
    if !ctx.get(c"released")?.truthy()? {
        ctx.set(c"released", flag(ctx, true)?)?;
        let queue = q(ctx.get(c"owner")?)?;
        let run = queue.get(c"running")?;
        let index = call(run, c"indexOf", &[ctx.get(c"task")?])?;
        if index.number()? >= 0. {
            call(run, c"splice", &[index, num(ctx, 1.)?])?;
        }
        call(queue, c"pump", &[])?;
    }
    undef(ctx)
}
pub(super) fn run<'a>(o: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(o, || {
        let task = a[0];
        let queue = q(o)?;
        call(
            queue,
            c"broadcast",
            &[fields(
                o,
                &[
                    ("type", text(o, "aux_event")?),
                    ("status", text(o, "processing")?),
                    ("task", pick(task, &[c"id", c"type", c"meta"])?),
                ],
            )?],
        )?;
        let ctx = fields(o, &[("owner", o), ("task", task), ("start", date_now(o)?)])?;
        let exec = async_result(o, || call(queue, c"execute", &[task]))?;
        let worked = then(exec, ctx, |ctx, a| {
            let o = ctx.get(c"owner")?;
            let queue = q(o)?;
            ctx.set(
                c"duration",
                num(ctx, date_now(o)?.number()? - ctx.get(c"start")?.number()?)?,
            )?;
            queue.set(
                c"totalProcessed",
                add_number(queue.get(c"totalProcessed")?, 1.)?,
            )?;
            queue.set(c"lastTaskTime", date_now(o)?)?;
            let value = if employee_distill(ctx.get(c"task")?)? {
                redact_employee(o, a[0])?
            } else {
                a[0]
            };
            ctx.set(c"value", value)?;
            persist(ctx)
        })?;
        let handled = recover(worked, ctx, |ctx, a| {
            let o = ctx.get(c"owner")?;
            let task = ctx.get(c"task")?;
            ctx.set(
                c"duration",
                num(ctx, date_now(o)?.number()? - ctx.get(c"start")?.number()?)?,
            )?;
            ctx.set(c"failed", flag(ctx, true)?)?;
            let cause = if employee_distill(task)? {
                error_value(ctx, "employee memory distillation failed")?
            } else {
                a[0]
            };
            ctx.set(c"error", cause)?;
            ctx.set(c"public", safe(root(o)?, cause, text(ctx, "aux failed")?)?)?;
            let failure = if !task.get(c"cancelled")?.truthy()? {
                call(q(o)?, c"recordFail", &[cause, task])?
            } else {
                null(o)?
            };
            ctx.set(c"failure", failure)?;
            persist(ctx)
        })?;
        let complete = function(ctx, "releaseSlot", 0, 0, |ctx, _| release(ctx))?;
        call(handled, c"finally", &[complete])
    })
}

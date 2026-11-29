use super::*;

pub(super) fn identity<'a>(j: L<'a>, target: L<'a>, message: L<'a>) -> Result<L<'a>> {
    let p = rt(j)?;
    let tool = j.get(c"tool")?;
    let key = args(j)?.get(c"idempotency_key")?;
    if trimmed(key)?.truthy()? {
        cat(
            j,
            &[
                text(j, "router:")?,
                tool,
                text(j, ":")?,
                id(p, key, "idempotency_key")?,
            ],
        )
    } else {
        cat(
            j,
            &[
                text(j, "router:")?,
                stable(
                    p,
                    &[tool, caller(j)?, ctx(j)?.get(c"turnId")?, target, message],
                )?,
            ],
        )
    }
}
fn target<'a>(j: L<'a>, raw: L<'a>, allow: bool) -> Result<L<'a>> {
    let p = rt(j)?;
    let id = id(p, raw, "target_session_id")?;
    let sid = caller(j)?;
    if id.equals(sid)? {
        return fail(
            p,
            "self_dispatch",
            "cannot route a task to the caller session",
            400,
        );
    }
    let records = opts(j)?.get(c"records")?;
    let c = get(records, sid)?;
    let t = get(records, id)?;
    if !t.truthy()? {
        return fail(p, "target_not_found", "target session not found", 404);
    }
    if !t.get(c"dirId")?.equals(c.get(c"dirId")?)? && !c.get(c"type")?.is_string("gateway")? {
        return fail(
            p,
            "cross_directory",
            "target session must be in the same directory",
            400,
        );
    }
    if ["aux", "gateway", "commander"].contains(&s(t.get(c"type")?)?.as_str()) {
        return fail(
            p,
            "invalid_target",
            "target must be a non-system worker session",
            400,
        );
    }
    let addon = p.get(c"host")?.get(c"addon")?;
    if call(addon, c"dispatchIsTerminalGateway", &[records, t])?.truthy()? {
        let term = call(addon, c"dispatchTerminalForRecord", &[records, t])?;
        return fail(
            p,
            "terminal_gateway_not_direct_target",
            &format!(
                "select terminal session {} instead of its execution gateway",
                s(term.get(c"id")?)?
            ),
            409,
        );
    }
    if !t.get(c"kind")?.is_string("chat")? {
        if !allow {
            return fail(
                p,
                "terminal_target_requires_explicit_opt_in",
                "terminal targets require allow_terminal=true",
                409,
            );
        }
        if !call(
            addon,
            c"dispatchExplicitlyNamesTerminal",
            &[ctx(j)?.get(c"userText")?, t],
        )?
        .truthy()?
        {
            return fail(p,"terminal_target_not_explicitly_requested","the originating user message must name the exact terminal session id or complete label",409);
        }
    }
    Ok(id)
}
fn canonical<'a>(j: L<'a>, work: impl FnOnce() -> Result<L<'a>>) -> Result<L<'a>> {
    recover(async_result(j, work)?, j, |j, a| {
        let e = a[0];
        let status = e.optional(c"status")?;
        if status
            .number_value()?
            .is_some_and(|v| [400., 403., 404., 409., 429.].contains(&v))
        {
            let code = s(fallback(e.get(c"code")?, "dispatch_rejected".into())?)?;
            return fail(rt(j)?, &code, &code, status.number()? as i32);
        }
        Err(e.throw_error())
    })
}
fn local(j: L<'_>) -> Result<L<'_>> {
    let a = args(j)?;
    let p = rt(j)?;
    let msg = clean(p, a.get(c"message")?, "message", MAX_MESSAGE)?;
    j.set(c"message", msg)?;
    let raw = a.get(c"target_session_id")?;
    let task = a.get(c"new_task")?;
    if raw.nullish()? == task.nullish()? {
        return invalid(p, "Provide exactly one of target_session_id or new_task");
    }
    if !raw.nullish()? {
        let id = target(j, raw, a.get(c"allow_terminal")?.is_true()?)?;
        j.set(c"identity", identity(j, id, msg)?)?;
        return deliver(j, id);
    }
    if a.get(c"allow_terminal")?.is_true()? || !object(task)? || task.is_array()? {
        return invalid(p, "new_task must be a chat task configuration");
    }
    allow(p, task, &["title", "cli", "model", "provider", "effort"])?;
    let cfg = fields(
        j,
        &[(
            "title",
            clean(p, task.get(c"title")?, "new_task.title", 120)?,
        )],
    )?;
    for (key, name) in [
        (c"cli", "cli"),
        (c"model", "model"),
        (c"provider", "provider"),
        (c"effort", "effort"),
    ] {
        let v = task.get(key)?;
        if !v.nullish()? {
            cfg.set(key, clean(p, v, &format!("new_task.{name}"), 256)?)?;
        }
    }
    let identity = identity(j, stringify(cfg)?, msg)?;
    j.set(c"identity", identity)?;
    if !callable(opts(j)?.get(c"createTask")?)? {
        return fail(
            p,
            "task_creation_unavailable",
            "canonical task creation is unavailable",
            503,
        );
    }
    cfg.set(
        c"dirId",
        get(opts(j)?.get(c"records")?, caller(j)?)?.get(c"dirId")?,
    )?;
    cfg.set(
        c"clientMsgId",
        cat(
            j,
            &[
                text(j, "router_")?,
                stable(p, &[caller(j)?, j.get(c"tool")?, identity])?,
            ],
        )?,
    )?;
    then(
        canonical(j, || port(j, c"createTask", &[cfg]))?,
        j,
        |j, a| {
            if !a[0].optional(c"ok")?.truthy()? {
                return must_ok(rt(j)?, a[0], "task_creation_failed", "task creation failed");
            }
            deliver(j, target(j, a[0].get(c"sessionId")?, false)?)
        },
    )
}

fn deliver<'a>(j: L<'a>, dest: L<'a>) -> Result<L<'a>> {
    const SYNC:&str="\n---\n[Sync relay] The host is streaming the reasoning/thinking this turn emits explicitly, plus safe dialogue progress, straight back to the dispatcher.\nJust complete the task normally and give your final answer; no receipt tool call is needed.";
    let p = rt(j)?;
    let mode = j.get(c"mode")?;
    let tool = j.get(c"tool")?;
    let sid = caller(j)?;
    let identity = j.get(c"identity")?;
    j.set(c"target", dest)?;
    let mut message = j.get(c"message")?;
    let op = if mode.is_string("async")? {
        let op = cat(
            j,
            &[
                text(j, "op_")?,
                stable(p, &[text(j, "dispatch-slave")?, tool, sid, dest, identity])?,
            ],
        )?;
        let receipt = include_str!("receipt.txt")
            .trim_end_matches('\n')
            .replace("{operationId}", &s(op)?);
        message = cat(j, &[message, text(j, &receipt)?])?;
        op
    } else {
        if mode.is_string("sync")? {
            message = cat(j, &[message, text(j, SYNC)?])?;
        }
        undef(j)?
    };
    let c = get(opts(j)?.get(c"records")?, sid)?;
    let label = or(
        c.optional(c"label")?,
        or(c.optional(c"name")?, fallback(sid, "unknown".into())?)?,
    )?;
    let verb = if tool.is_string("dispatch_master")? {
        "[Dispatched (two-way) by: "
    } else {
        "[Dispatched by: "
    };
    let message = cat(
        j,
        &[
            text(j, verb)?,
            label,
            text(j, " · ")?,
            sid,
            text(j, "]\n\n")?,
            message,
        ],
    )?;
    let one_way = mode.is_string("none")?;
    let spec = fields(
        j,
        &[
            ("ownerSessionId", sid),
            ("replyTo", if one_way { null(j)? } else { sid }),
            ("oneWay", flag(j, one_way)?),
            ("resultMode", mode),
            ("requireIdle", flag(j, false)?),
            ("idempotencyKey", identity),
            ("operationId", op),
        ],
    )?;
    then(
        canonical(j, || port(j, c"dispatchToSession", &[dest, message, spec]))?,
        j,
        |j, a| {
            let r = must_ok(rt(j)?, a[0], "dispatch_rejected", "dispatch was rejected")?;
            let target = j.get(c"target")?;
            let task = absent(r.get(c"taskId")?)?;
            let projected = fields(
                j,
                &[
                    ("callerSessionId", caller(j)?),
                    (
                        "callerTurnId",
                        fallback(ctx(j)?.get(c"turnId")?, "".into())?,
                    ),
                    (
                        "callerRequestId",
                        fallback(ctx(j)?.get(c"requestId")?, "".into())?,
                    ),
                    ("targetSessionId", target),
                    ("taskId", task),
                    ("operationId", r.get(c"operationId")?),
                    ("status", fallback(r.get(c"status")?, "admitted".into())?),
                    ("duplicate", flag(j, r.get(c"duplicate")?.is_true()?)?),
                    ("resultMode", j.get(c"mode")?),
                    ("taskStart", flag(j, false)?),
                    ("taskSource", text(j, "task-shell")?),
                    ("taskText", text(j, "")?),
                ],
            )?;
            let out = copy(
                r,
                &[
                    ("targetSessionId", target),
                    ("taskId", task),
                    ("idempotencyKey", j.get(c"identity")?),
                ],
            )?;
            then(
                recover(
                    async_result(j, || port(j, c"onAdmitted", &[projected]))?,
                    j,
                    noop,
                )?,
                out,
                constant,
            )
        },
    )
}
fn timeout(j: L<'_>) -> Result<f64> {
    let v = args(j)?.get(c"timeout_seconds")?;
    if v.nullish()? {
        return Ok(DEFAULT_TIMEOUT);
    }
    let n = v.explicit_number()?;
    if !n.is_finite() || n <= 0. {
        return invalid(rt(j)?, "timeout_seconds must be positive");
    }
    Ok((n * 1000.).round().clamp(1000., MAX_TIMEOUT))
}
pub(super) fn route(j: L<'_>) -> Result<L<'_>> {
    let master = j.get(c"tool")?.is_string("dispatch_master")?;
    let a = args(j)?;
    let mut keys = vec![
        "machine_id",
        "target_session_id",
        "new_task",
        "message",
        "idempotency_key",
        "allow_terminal",
    ];
    if master {
        keys.extend(["mode", "timeout_seconds"]);
    }
    allowed(j, &keys)?;
    let mode = if master {
        let v = string_or_empty(a.get(c"mode")?)?;
        if !v.is_string("async")? && !v.is_string("sync")? {
            return invalid(rt(j)?, "mode must be sync or async");
        }
        if v.is_string("async")? && !a.get(c"timeout_seconds")?.nullish()? {
            return invalid(rt(j)?, "timeout_seconds is only valid when mode is sync");
        }
        if v.is_string("sync")? {
            timeout(j)?;
        }
        v
    } else {
        text(j, "none")?
    };
    j.set(c"mode", mode)?;
    then(remote::is_remote(j)?, j, |j, a| {
        let work = async_result(j, || {
            if a[0].truthy()? {
                remote::admit(j)
            } else {
                local(j)
            }
        })?;
        let ok = function(j, "admitted", 1, 1, admitted)?;
        if !j.get(c"tool")?.is_string("dispatch_master")? {
            return call(work, c"then", &[ok]);
        }
        let fail = function(j, "rejected", 1, 1, |j, a| {
            let e = a[0];
            let code = fallback(e.optional(c"code")?, "dispatch_rejected".into())?;
            if !code.is_string("dispatch_rejected")? && !code.is_string("target_busy")? {
                return Err(e.throw_error());
            }
            fields(
                j,
                &[
                    ("ok", flag(j, false)?),
                    ("fifo", flag(j, true)?),
                    ("status", text(j, "rejected_possible_fifo")?),
                    (
                        "error",
                        or(
                            e.optional(c"message")?,
                            or(e.optional(c"error")?, string(e)?)?,
                        )?,
                    ),
                    ("code", code),
                    ("target_session_id", args(j)?.get(c"target_session_id")?),
                    ("retryable", flag(j, true)?),
                ],
            )
        })?;
        call(work, c"then", &[ok, fail])
    })
}
fn queue<'a>(out: L<'a>, a: L<'a>) -> Result<()> {
    let q = a.get(c"queue")?;
    let state = if object(q)? {
        q.get(c"state")?
    } else {
        text(a, "unknown")?
    };
    out.set(c"queued", flag(a, !state.is_string("started")?)?)?;
    out.set(c"queue_state", state)?;
    if state.is_string("queued")? {
        let pos = q.get(c"position")?;
        if finite(pos)? {
            out.set(c"queue_position", pos)?;
            out.set(c"queue_length", q.get(c"length")?)?;
        }
        out.set(c"instruction",text(a,"The task sits in the target FIFO. To re-route it elsewhere, call dispatch_cancel with this operation_id first (a queued task is removed silently, the worker never sees it), then route to the new target — re-dispatching without cancelling runs the task twice. To keep waiting, do nothing.")?)?;
    }
    Ok(())
}
fn admitted<'a>(j: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    let a = args[0];
    let dest = a.get(c"targetSessionId")?;
    let mode = j.get(c"mode")?;
    let out = ok_fields(
        j,
        &[
            ("status", a.get(c"status")?),
            ("operation_id", a.get(c"operationId")?),
            ("target_session_id", dest),
            ("execution_session_id", or(a.get(c"chatId")?, dest)?),
            ("task_id", a.get(c"taskId")?),
            ("duplicate", a.get(c"duplicate")?),
        ],
    )?;
    if a.get(c"remoteMachineId")?.truthy()? {
        out.set(c"machine_id", a.get(c"remoteMachineId")?)?;
        out.set(c"machine_name", a.get(c"remoteMachineName")?)?;
        out.set(c"remote_operation_id", a.get(c"remoteOperationId")?)?;
    }
    if mode.is_string("none")? {
        queue(out, a)?;
        return Ok(out);
    }
    out.set(c"mode", mode)?;
    if mode.is_string("async")? {
        queue(out, a)?;
        out.set(c"admitted", flag(j, true)?)?;
        out.set(c"instruction",text(j,"Do not poll, inspect, or wait on the worker. Continue only independent work, then end this turn naturally. MultiCC will inject the dispatch result as a new message and wake this session automatically.")?)?;
        return Ok(out);
    }
    j.set(c"out", out)?;
    j.set(c"admitted", a)?;
    let timeout = timeout(j)?;
    let sub = remote::subscribe(j, a)?;
    let pending = async_result(j, || {
        j.set(c"deadline", num(j, now_ms(rt(j)?)? + timeout)?)?;
        poll(j, &mut [])
    })?;
    call(
        pending,
        c"finally",
        &[function(sub, "unsubscribe", 0, 0, |s, _| {
            s.catch(|| s.call_plain(&[]))?;
            undef(s)
        })?],
    )
}
fn poll<'a>(j: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let out = j.get(c"out")?;
    then(ops(j, c"get", &[out.get(c"operation_id")?])?, j, |j, a| {
        let p = rt(j)?;
        let v = a[0];
        if !v.truthy()? {
            return fail(
                p,
                "operation_not_found",
                "dispatch operation not found",
                404,
            );
        }
        let out = j.get(c"out")?;
        let status = v.get(c"status")?;
        if term(status)? {
            let msg = dispatch::result_text(v)?;
            let ok = status.is_string("completed")?;
            out.set(c"operation_id", v.get(c"id")?)?;
            out.set(c"status", status)?;
            out.set(c"ok", flag(j, ok)?)?;
            out.set(c"queued", flag(j, false)?)?;
            out.set(c"result", msg)?;
            if !ok {
                out.set(c"error", or(msg, status)?)?;
            }
            return Ok(out);
        }
        let deadline = j.get(c"deadline")?.number()?;
        if now_ms(p)? >= deadline {
            queue(out, j.get(c"admitted")?)?;
            out.set(c"ok", flag(j, false)?)?;
            out.set(c"status", text(j, "pending")?)?;
            out.set(c"timed_out", flag(j, true)?)?;
            out.set(c"instruction",text(j,"The worker is still running. Retry dispatch_master with the same idempotency_key and mode=\"sync\" to reattach without creating a duplicate operation.")?)?;
            return Ok(out);
        }
        let ms = (deadline - now_ms(p)?)
            .max(1.)
            .min(opts(j)?.get(c"pollIntervalMs")?.number()?);
        let work = p.get(c"host")?.get(c"sleep")?.call_plain(&[
            num(j, ms)?,
            j.get(c"options")?.get(c"signal")?,
            opts(j)?.get(c"setTimeoutFn")?,
            opts(j)?.get(c"clearTimeoutFn")?,
        ])?;
        then(work, j, poll)
    })
}

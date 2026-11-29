use super::*;

pub(super) fn result_text(v: L<'_>) -> Result<L<'_>> {
    let r = v.get(c"result")?;
    trimmed(or(
        r.optional(c"text")?,
        or(
            r.optional(c"error")?,
            fallback(v.get(c"lastError")?, "".into())?,
        )?,
    )?)
}

pub(super) fn receipt(j: L<'_>) -> Result<L<'_>> {
    allowed(j, &["operation_id", "result", "status"])?;
    let op = trimmed(args(j)?.get(c"operation_id")?)?;
    if !op.truthy()? {
        return invalid(rt(j)?,"operation_id is required: it is printed in the dispatched task text ([Receipt required] dispatch_slave({operation_id:...})) and is returned to the dispatcher as operation_id");
    }
    let op = id(rt(j)?, op, "operation_id")?;
    then(ops(j, c"get", &[op])?, j, receipt_for)
}
fn receipt_for<'a>(j: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let op = a[0];
    let p = rt(j)?;
    if !op.optional(c"kind")?.is_string("dispatch")? {
        return fail(
            p,
            "operation_not_found",
            "dispatch operation not found",
            404,
        );
    }
    let spec = op.get(c"spec")?;
    if !spec.get(c"chatId")?.equals(caller(j)?)? {
        return fail(
            p,
            "dispatch_not_addressed_to_caller",
            "this dispatch was sent to another session",
            403,
        );
    }
    let mode = spec.get(c"resultMode")?;
    if !mode.is_string("async")? && !mode.is_string("tool")? {
        return fail(
            p,
            "invalid_result_mode",
            "dispatch_slave is only accepted for an async dispatch",
            409,
        );
    }
    let a = args(j)?;
    let status = string(coalesce(a.get(c"status")?, text(j, "completed")?)?)?;
    if !status.is_string("completed")? && !status.is_string("failed")? {
        return invalid(p, "status must be completed or failed");
    }
    let msg = clean(p, a.get(c"result")?, "result", MAX_RESULT)?;
    let prior = op.get(c"status")?;
    let terminal = term(prior)?;
    if terminal
        && !op
            .get(c"result")?
            .optional(c"source")?
            .is_string("missing_dispatch_slave")?
    {
        return fields(
            j,
            &[
                ("ok", flag(j, prior.is_string("completed")?)?),
                ("accepted", flag(j, true)?),
                ("duplicate", flag(j, true)?),
                ("status", prior),
                ("operation_id", op.get(c"id")?),
            ],
        );
    }
    let spec = fields(
        j,
        &[
            ("status", status),
            ("sessionName", caller(j)?),
            ("text", msg),
            ("source", text(j, "dispatch_slave")?),
        ],
    )?;
    if status.is_string("failed")? {
        spec.set(c"error", msg)?;
    }
    let mut call_args = vec![op.get(c"id")?, spec];
    if terminal {
        call_args.push(fields(j, &[("resettle", flag(j, true)?)])?);
    }
    let out = fields(
        j,
        &[
            ("ok", flag(j, status.is_string("completed")?)?),
            ("accepted", flag(j, true)?),
            ("status", status),
            ("operation_id", op.get(c"id")?),
        ],
    )?;
    if terminal {
        out.set(c"corrected", flag(j, true)?)?;
    }
    j.set(c"out", out)?;
    then(port(j, c"completeDispatch", &call_args)?, j, |j, a| {
        if !a[0].optional(c"ok")?.is_true()? {
            return fail(
                rt(j)?,
                &s(fallback(
                    a[0].optional(c"code")?,
                    "completion_rejected".into(),
                )?)?,
                "dispatch result could not be persisted",
                409,
            );
        }
        let out = j.get(c"out")?;
        if !out.get(c"corrected")?.is_true()? {
            out.set(c"duplicate", flag(j, a[0].get(c"idempotent")?.truthy()?)?)?;
        }
        Ok(out)
    })
}

pub(super) fn cancel(j: L<'_>) -> Result<L<'_>> {
    allowed(j, &["operation_id", "reason", "cancel_running"])?;
    let p = rt(j)?;
    if !callable(opts(j)?.get(c"cancelQueuedEntry")?)?
        || !callable(opts(j)?.get(c"operations")?.get(c"cancelDispatch")?)?
    {
        return fail(
            p,
            "cancel_unavailable",
            "dispatch cancellation is not available on this host",
            503,
        );
    }
    let a = args(j)?;
    let op = id(p, a.get(c"operation_id")?, "operation_id")?;
    j.set(c"id", op)?;
    j.set(
        c"reason",
        fallback(
            opt_text(p, a.get(c"reason")?, "reason", 500)?,
            "cancelled by dispatcher".into(),
        )?,
    )?;
    then(ops(j, c"get", &[op])?, j, |j, a| {
        let op = a[0];
        let p = rt(j)?;
        let id = j.get(c"id")?;
        if !op.truthy()? {
            return fail(
                p,
                "operation_not_found",
                "dispatch operation not found",
                404,
            );
        }
        if !op.get(c"kind")?.is_string("dispatch")? {
            return fail(p, "not_a_dispatch", "operation is not a dispatch", 409);
        }
        if !op.get(c"ownerSessionId")?.equals(caller(j)?)? {
            return fail(
                p,
                "forbidden",
                "only the dispatching session can cancel its own dispatch",
                403,
            );
        }
        let status = op.get(c"status")?;
        if term(status)? {
            return ok_fields(
                j,
                &[
                    ("operation_id", id),
                    ("status", status),
                    ("already_terminal", flag(j, true)?),
                    (
                        "note",
                        text(
                            j,
                            "the operation already reached a terminal state; nothing was cancelled",
                        )?,
                    ),
                ],
            );
        }
        let spec = op.get(c"spec")?;
        let machine = spec.optional(c"remoteMachineId")?;
        if machine.truthy()? {
            let cm = p.get(c"cm")?;
            if !cm.truthy()? {
                return fail(
                    p,
                    "cancel_unavailable",
                    "cross-machine cancel is not configured",
                    503,
                );
            }
            j.set(c"machine", machine)?;
            j.set(c"prior", status)?;
            let body = fields(
                j,
                &[
                    ("reason", j.get(c"reason")?),
                    (
                        "cancelRunning",
                        flag(j, args(j)?.get(c"cancel_running")?.is_true()?)?,
                    ),
                ],
            )?;
            return then(
                call(
                    cm,
                    c"requestJson",
                    &[
                        machine,
                        text(j, "POST")?,
                        path_id(j, "/api/cross-machine/dispatches/", id, "/cancel")?,
                        body,
                    ],
                )?,
                j,
                remote_cancel,
            );
        }
        let chat = or(spec.optional(c"chatId")?, spec.optional(c"targetId")?)?;
        let entry = or(
            op.get(c"requestOutboxId")?,
            cat(j, &[text(j, "operation:")?, id, text(j, ":request")?])?,
        )?;
        j.set(c"chat", chat)?;
        j.set(c"entry", entry)?;
        let request = fields(j, &[("actor", caller(j)?), ("reason", j.get(c"reason")?)])?;
        then(
            port(j, c"cancelQueuedEntry", &[chat, entry, request])?,
            j,
            |j, a| {
                if a[0].get(c"ok")?.truthy()? {
                    return settle(
                        j,
                        "queued",
                        "removed from the target FIFO before delivery; the worker never sees it",
                    );
                }
                then(
                    port(j, c"schedulerStatus", &[j.get(c"chat")?])?,
                    j,
                    |j, a| {
                        let active = a[0].optional(c"active")?;
                        let entry = j.get(c"entry")?;
                        if active.truthy()?
                            && (active.get(c"entryId")?.equals(entry)?
                                || active.get(c"deliveryId")?.equals(entry)?)
                        {
                            if !args(j)?.get(c"cancel_running")?.is_true()? {
                                return fail(rt(j)?,"already_running","the task already left the FIFO and is running on the target; pass cancel_running=true to interrupt that turn",409);
                            }
                            if !callable(opts(j)?.get(c"cancelActiveTurnFn")?)? {
                                return fail(
                                    rt(j)?,
                                    "cancel_unavailable",
                                    "running-turn cancellation is not available on this host",
                                    503,
                                );
                            }
                            let req = fields(
                                j,
                                &[
                                    ("source", text(j, "dispatch_cancel")?),
                                    ("reason", j.get(c"reason")?),
                                ],
                            )?;
                            return then(
                                port(j, c"cancelActiveTurnFn", &[j.get(c"chat")?, req])?,
                                j,
                                |j, _| {
                                    settle(
                                        j,
                                        "running",
                                        "the running turn was interrupted on the target",
                                    )
                                },
                            );
                        }
                        settle(j,"untrackable","no queued or running trace of the task remained; only the operation record was settled")
                    },
                )
            },
        )
    })
}
fn settle<'a>(j: L<'a>, disposition: &str, note: &str) -> Result<L<'a>> {
    let id = j.get(c"id")?;
    let disp = text(j, disposition)?;
    let spec = fields(j, &[("reason", j.get(c"reason")?), ("disposition", disp)])?;
    let out = ok_fields(
        j,
        &[
            ("operation_id", id),
            ("status", text(j, "cancelled")?),
            ("disposition", disp),
            ("note", text(j, note)?),
        ],
    )?;
    j.set(c"out", out)?;
    then(ops(j, c"cancelDispatch", &[id, spec])?, j, |j, a| {
        let id = j.get(c"id")?;
        if a[0].optional(c"raced")?.truthy()? {
            return ok_fields(
                j,
                &[
                    ("operation_id", id),
                    ("status", a[0].get(c"status")?),
                    ("already_terminal", flag(j, true)?),
                    (
                        "note",
                        text(
                            j,
                            "the task reached a terminal state while the cancel was in flight",
                        )?,
                    ),
                ],
            );
        }
        j.catch(|| port(j, c"onDispatchCancelled", &[id]))?;
        j.get(c"out")
    })
}
fn remote_cancel<'a>(j: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let r = a[0];
    let id = j.get(c"id")?;
    let data = r.optional(c"data")?;
    let machine = j.get(c"machine")?;
    if !r.truthy()? || r.get(c"status")?.number()? >= 400. || !data.optional(c"ok")?.is_true()? {
        let msg = or(
            data.optional(c"error")?,
            text(j, &format!("failed to cancel remote dispatch {}", s(id)?))?,
        )?;
        return fail(
            rt(j)?,
            &s(fallback(
                data.optional(c"code")?,
                "remote_cancel_failed".into(),
            )?)?,
            &s(msg)?,
            fallback(r.optional(c"status")?, V::Number(502.))?.number()? as i32,
        );
    }
    remote::release(rt(j)?, machine, id)?;
    if data.get(c"alreadyTerminal")?.truthy()? {
        return ok_fields(
            j,
            &[
                ("operation_id", id),
                ("machine_id", machine),
                ("status", or(data.get(c"status")?, j.get(c"prior")?)?),
                ("already_terminal", flag(j, true)?),
                (
                    "note",
                    text(j, "the remote task already reached a terminal state")?,
                ),
            ],
        );
    }
    let disp = fallback(data.get(c"disposition")?, "remote".into())?;
    j.set(c"disposition", disp)?;
    then(
        ops(
            j,
            c"cancelDispatch",
            &[
                id,
                fields(j, &[("reason", j.get(c"reason")?), ("disposition", disp)])?,
            ],
        )?,
        j,
        |j, a| {
            let status = if a[0].optional(c"raced")?.truthy()? {
                a[0].get(c"status")?
            } else {
                text(j, "cancelled")?
            };
            ok_fields(
                j,
                &[
                    ("operation_id", j.get(c"id")?),
                    ("machine_id", j.get(c"machine")?),
                    ("status", status),
                    ("disposition", j.get(c"disposition")?),
                    ("note", text(j, "cancelled on remote machine")?),
                ],
            )
        },
    )
}

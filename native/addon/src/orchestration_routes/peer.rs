use super::*;
mod admission;
fn owner(p: L<'_>) -> Result<L<'_>> {
    p.get(c"owner")
}
fn machine_session(p: L<'_>) -> Result<L<'_>> {
    cat(p, &[text(p, "__remote_machine__:")?, owner(p)?])
}
fn hidden(v: L<'_>) -> Result<bool> {
    let t = v.optional(c"type")?;
    Ok(t.is_string("aux")? || t.is_string("gateway")? || t.is_string("commander")?)
}
fn directory_list(d: L<'_>) -> Result<L<'_>> {
    if callable(d.get(c"listDirectories")?)? {
        call(d, c"listDirectories", &[])
    } else {
        array(d)
    }
}
fn trim(v: L<'_>) -> Result<L<'_>> {
    call(string(or(v, text(v, "")?)?)?, c"trim", &[])
}
fn targets(p: L<'_>) -> Result<L<'_>> {
    let d = deps(p)?;
    let dirs = directory_list(d)?;
    let names = map(p)?;
    let directories = array(p)?;
    dirs.for_each(|dir| {
        let id = dir.get(c"id")?;
        let label = or(dir.get(c"name")?, or(dir.get(c"path")?, id)?)?;
        put(names, id, label)?;
        if length(directories)? < 40 {
            push(
                directories,
                fields(
                    p,
                    &[
                        ("id", id),
                        ("name", label),
                        ("path", or(dir.get(c"path")?, null(p)?)?),
                    ],
                )?,
            )?;
        }
        Ok(())
    })?;
    let sessions = array(p)?;
    call(d.get(c"records")?, c"entries", &[])?.for_each_while(|pair| {
        let id = pair.element(0)?;
        let rec = pair.element(1)?;
        if !rec.truthy()?
            || hidden(rec)?
            || rec.get(c"taskExecutionSlot")?.is_true()?
            || rec.get(c"archived")?.is_true()?
        {
            return Ok(true);
        }
        if rec.get(c"kind")?.is_string("chat")?
            && id.kind()? == sys::ValueType::napi_string
            && call(id, c"endsWith", &[text(p, "-gw-chat")?])?.truthy()?
        {
            return Ok(true);
        }
        let dir = or(rec.get(c"dirId")?, null(p)?)?;
        let row = fields(
            p,
            &[
                ("id", id),
                ("label", or(rec.get(c"label")?, or(rec.get(c"name")?, id)?)?),
                ("kind", or(rec.get(c"kind")?, text(p, "chat")?)?),
                ("cli", or(rec.get(c"cli")?, null(p)?)?),
                ("dirId", dir),
                (
                    "dirName",
                    if dir.truthy()? {
                        or(get(names, dir)?, null(p)?)?
                    } else {
                        null(p)?
                    },
                ),
                (
                    "busy",
                    flag(
                        p,
                        callable(d.get(c"isTargetBusy")?)?
                            && call(d, c"isTargetBusy", &[id])?.truthy()?,
                    )?,
                ),
            ],
        )?;
        if rec.get(c"taskBoundTaskId")?.truthy()? {
            row.set(c"taskId", rec.get(c"taskBoundTaskId")?)?;
        }
        push(sessions, row)?;
        Ok(length(sessions)? < 60)
    })?;
    respond(
        p,
        200,
        fields(
            p,
            &[
                ("ok", flag(p, true)?),
                ("directories", directories),
                ("sessions", sessions),
            ],
        )?,
    )
}
fn receipt(op: L<'_>, resettle: bool) -> Result<L<'_>> {
    let spec = op.get(c"spec")?;
    let result = op.get(c"result")?;
    let mut at = or(op.get(c"completedAt")?, op.get(c"updatedAt")?)?;
    if !at.truthy()? {
        at = date_now(op)?;
    }
    fields(
        op,
        &[
            ("operationId", op.get(c"id")?),
            ("status", op.get(c"status")?),
            ("terminal", flag(op, dispatch::terminal(op)?)?),
            (
                "result",
                if result.truthy()? && object(result)? {
                    result
                } else {
                    obj(op)?
                },
            ),
            ("lastError", or(op.get(c"lastError")?, null(op)?)?),
            (
                "settle",
                num(op, or(op.get(c"resultSettles")?, num(op, 1.)?)?.number()?)?,
            ),
            ("resettle", flag(op, resettle)?),
            (
                "targetSessionId",
                or(spec.optional(c"targetId")?, null(op)?)?,
            ),
            (
                "targetLabel",
                or(spec.optional(c"targetLabel")?, text(op, "")?)?,
            ),
            ("executionSessionId", or(dispatch::target(op)?, null(op)?)?),
            ("taskId", or(spec.optional(c"taskId")?, null(op)?)?),
            ("completedAt", at),
        ],
    )
}
fn unsub<'a>(p: L<'a>, op: L<'a>, remove: bool) -> Result<()> {
    let subs = p.get(c"subscriptions")?;
    let f = get(subs, op)?;
    if callable(f)? {
        if remove {
            delete(subs, op)?;
        }
        p.catch(|| f.call_plain(&[]))?;
    }
    Ok(())
}
fn notify<'a>(p: L<'a>, event: &str, payload: L<'a>) -> Result<()> {
    call(
        deps(p)?,
        c"notifyRemoteEvent",
        &[fields(
            p,
            &[
                ("masterMachineId", owner(p)?),
                ("event", text(p, event)?),
                ("payload", payload),
            ],
        )?],
    )?;
    Ok(())
}
pub(super) fn route<'a>(p: L<'a>, name: &str) -> Result<L<'a>> {
    let req = p.get(c"req")?;
    let grant = req.get(c"grant")?;
    let owner_id = grant.optional(c"ownerId")?;
    if !owner_id.truthy()? {
        return coded(p, 403, "machine_grant_required", "grant required");
    }
    p.set(c"owner", owner_id)?;
    p.set(c"grant", grant)?;
    match name {
        "cross-machine-targets" => return targets(p),
        "cross-machine-admit" => return admission::admit(p),
        "cross-machine-pending-receipts" => {
            let q = fields(
                p,
                &[
                    ("kind", text(p, "dispatch")?),
                    ("ownerSessionId", machine_session(p)?),
                ],
            )?;
            return then(references(p, q)?, p, |p, a| {
                p.set(c"refs", a[0])?;
                p.set(c"at", num(p, 0.)?)?;
                p.set(c"receipts", array(p)?)?;
                next_receipt(p)
            });
        }
        _ => {}
    }
    let mut op_id = param(p, c"opId")?;
    if name == "cross-machine-ack" {
        op_id = trim(or(op_id, body(p)?.get(c"operationId")?)?)?;
    }
    p.set(c"opId", op_id)?;
    let pending = if op_id.truthy()? || name != "cross-machine-ack" {
        call(ops(p)?, c"get", &[op_id])?
    } else {
        null(p)?
    };
    then(pending, p, |p, a| {
        let op = a[0];
        if !op.truthy()?
            || !op.get(c"kind")?.is_string("dispatch")?
            || !op
                .get(c"spec")?
                .optional(c"remoteMasterMachineId")?
                .equals(owner(p)?)?
        {
            return coded(p, 404, "dispatch_not_found", "remote dispatch not found");
        }
        p.set(c"operation", op)?;
        match s(p.get(c"op")?)?.as_str() {
            "cross-machine-status" => {
                let chat = dispatch::target(op)?;
                let sched = scheduler(p)?;
                let read = if chat.truthy()? && sched.truthy()? {
                    recover(call(sched, c"status", &[chat])?, p, |p, _| null(p))?
                } else {
                    null(p)?
                };
                then(read, p, |p, a| {
                    let op = p.get(c"operation")?;
                    let v = receipt(op, false)?;
                    dispatch::queue_fields(v, op, a[0])?;
                    for k in [c"createdAt", c"startedAt", c"updatedAt"] {
                        v.set(k, or(op.get(k)?, null(p)?)?)?;
                    }
                    respond(
                        p,
                        200,
                        fields(p, &[("ok", flag(p, true)?), ("dispatch", v)])?,
                    )
                })
            }
            "cross-machine-ack" => {
                let settle = coalesce(p.get(c"req")?.get(c"settle")?, body(p)?.get(c"settle")?)?
                    .number()?
                    .max(1.);
                let n = num(p, settle)?;
                p.set(c"settle", n)?;
                let op_id = p.get(c"opId")?;
                unsub(p, op_id, true)?;
                let ops = ops(p)?;
                let v = if callable(ops.get(c"ackRemoteReceipt")?)? {
                    call(ops, c"ackRemoteReceipt", &[op_id, n])?
                } else {
                    fields(p, &[("ackedSettle", n)])?
                };
                then(v, p, |p, a| {
                    respond(
                        p,
                        200,
                        fields(
                            p,
                            &[
                                ("ok", flag(p, true)?),
                                ("operationId", p.get(c"opId")?),
                                (
                                    "ackedSettle",
                                    or(a[0].get(c"ackedSettle")?, p.get(c"settle")?)?,
                                ),
                            ],
                        )?,
                    )
                })
            }
            _ => cancel(p, op),
        }
    })
}
fn next_receipt(p: L<'_>) -> Result<L<'_>> {
    let refs = p.get(c"refs")?;
    let mut i = p.get(c"at")?.number()? as u32;
    let receipts = p.get(c"receipts")?;
    while length(receipts)? < 100 && i < length(refs)? {
        let r = refs.element(i)?;
        i += 1;
        if !dispatch::terminal(r)? {
            continue;
        }
        p.set(c"at", num(p, i.into())?)?;
        return then(call(ops(p)?, c"get", &[r.get(c"id")?])?, p, |p, a| {
            let full = a[0];
            if full.truthy()?
                && full
                    .get(c"spec")?
                    .optional(c"remoteMasterMachineId")?
                    .equals(owner(p)?)?
            {
                let n = or(full.get(c"resultSettles")?, num(p, 1.)?)?.number()?;
                let ack = or(full.get(c"remoteReceiptAckedSettle")?, num(p, 0.)?)?.number()?;
                if !(ack >= n) {
                    push(p.get(c"receipts")?, receipt(full, n > 1.)?)?;
                }
            }
            next_receipt(p)
        });
    }
    respond(
        p,
        200,
        fields(p, &[("ok", flag(p, true)?), ("receipts", receipts)])?,
    )
}
fn cancel<'a>(p: L<'a>, op: L<'a>) -> Result<L<'a>> {
    if dispatch::terminal(op)? {
        return respond(
            p,
            200,
            fields(
                p,
                &[
                    ("ok", flag(p, true)?),
                    ("operationId", p.get(c"opId")?),
                    ("status", op.get(c"status")?),
                    ("alreadyTerminal", flag(p, true)?),
                ],
            )?,
        );
    }
    let reason = slice(
        string(or(
            body(p)?.get(c"reason")?,
            text(p, "cancelled by remote dispatcher")?,
        )?)?,
        0.,
        Some(500.),
    )?;
    p.set(c"reason", reason)?;
    let sched = scheduler(p)?;
    if !sched.truthy()? {
        return finish_cancel(p, "untrackable");
    }
    let chat = dispatch::target(op)?;
    let entry = dispatch::entry(op)?;
    p.set(c"chat", chat)?;
    p.set(c"entry", entry)?;
    let input = fields(
        p,
        &[
            ("actor", cat(p, &[text(p, "remote:")?, owner(p)?])?),
            ("reason", reason),
        ],
    )?;
    then(
        call(sched, c"cancelQueued", &[chat, entry, input])?,
        p,
        |p, a| {
            if a[0].optional(c"ok")?.truthy()? {
                return finish_cancel(p, "queued");
            }
            let status = call(scheduler(p)?, c"status", &[p.get(c"chat")?])?;
            then(recover(status, p, |p, _| null(p))?, p, |p, a| {
                if !dispatch::active_matches(a[0], p.get(c"entry")?)? {
                    return finish_cancel(p, "untrackable");
                }
                let b = body(p)?;
                if !b.get(c"cancelRunning")?.is_true()? && !b.get(c"cancel_running")?.is_true()? {
                    return coded(p,409,"already_running","the task already left the FIFO and is running on the remote target; pass cancel_running=true to interrupt that turn");
                }
                let d = deps(p)?;
                if !callable(d.get(c"cancelActiveTurn")?)? {
                    return coded(
                        p,
                        503,
                        "cancel_unavailable",
                        "running-turn cancellation unavailable",
                    );
                }
                then(
                    call(
                        d,
                        c"cancelActiveTurn",
                        &[
                            p.get(c"chat")?,
                            fields(
                                p,
                                &[
                                    ("source", text(p, "dispatch_cancel")?),
                                    ("reason", p.get(c"reason")?),
                                ],
                            )?,
                        ],
                    )?,
                    p,
                    |p, _| finish_cancel(p, "running"),
                )
            })
        },
    )
}
fn finish_cancel<'a>(p: L<'a>, disposition: &str) -> Result<L<'a>> {
    let op_id = p.get(c"opId")?;
    unsub(p, op_id, true)?;
    let disposition = text(p, disposition)?;
    p.set(c"disposition", disposition)?;
    then(
        call(
            ops(p)?,
            c"cancelDispatch",
            &[
                op_id,
                fields(
                    p,
                    &[("reason", p.get(c"reason")?), ("disposition", disposition)],
                )?,
            ],
        )?,
        p,
        |p, a| {
            let d = deps(p)?;
            let id = p.get(c"opId")?;
            let op = a[0].optional(c"operation")?;
            if callable(d.get(c"onDispatchCancelled")?)? {
                p.catch(|| call(d, c"onDispatchCancelled", &[id]))?;
            }
            if op.truthy()? && callable(d.get(c"notifyRemoteEvent")?)? {
                notify(p, "receipt", receipt(op, false)?)?;
            }
            let raced = a[0].optional(c"raced")?;
            respond(
                p,
                200,
                fields(
                    p,
                    &[
                        ("ok", flag(p, true)?),
                        ("operationId", id),
                        (
                            "status",
                            if raced.truthy()? {
                                a[0].get(c"status")?
                            } else {
                                text(p, "cancelled")?
                            },
                        ),
                        ("alreadyTerminal", flag(p, raced.is_true()?)?),
                        ("disposition", p.get(c"disposition")?),
                    ],
                )?,
            )
        },
    )
}

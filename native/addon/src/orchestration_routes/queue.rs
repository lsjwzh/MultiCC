use super::*;
pub(super) fn action(p: L<'_>) -> Result<L<'_>> {
    let b = body(p)?;
    let name = s(call(
        string(or(b.get(c"action")?, text(p, "")?)?)?,
        c"trim",
        &[],
    )?)?;
    if !matches!(
        name.as_str(),
        "retry"
            | "resume"
            | "skip"
            | "cancel"
            | "cancel_queued"
            | "insert_queued"
            | "reorder_queued"
            | "edit_queued"
            | "resolve"
    ) {
        return problem(p, 400, "invalid_action");
    }
    if !b.get(c"confirm")?.is_true()? {
        return respond(
            p,
            409,
            fields(
                p,
                &[
                    ("error", text(p, "confirmation_required")?),
                    (
                        "note",
                        text(
                            p,
                            "This action changes the active task and may advance the FIFO queue.",
                        )?,
                    ),
                ],
            )?,
        );
    }
    p.set(c"action", text(p, &name)?)?;
    let d = deps(p)?;
    let id = id(p)?;
    let actor = text(p, "user")?;
    let entry = b.get(c"entryId")?;
    let sched = scheduler(p)?;
    let promise = match name.as_str() {
        "cancel" => {
            if !callable(d.get(c"cancelActiveTurn")?)? {
                return respond(
                    p,
                    409,
                    fields(
                        p,
                        &[
                            ("ok", flag(p, false)?),
                            ("code", text(p, "cancel_unsupported")?),
                        ],
                    )?,
                );
            }
            call(
                d,
                c"cancelActiveTurn",
                &[
                    id,
                    fields(
                        p,
                        &[
                            ("source", text(p, "manual_cancel")?),
                            ("reason", or(b.get(c"reason")?, text(p, "user_cancelled")?)?),
                            (
                                "operationId",
                                or(
                                    header(p, "Idempotency-Key")?,
                                    or(
                                        b.get(c"idempotencyKey")?,
                                        or(b.get(c"operationId")?, null(p)?)?,
                                    )?,
                                )?,
                            ),
                        ],
                    )?,
                ],
            )?
        }
        "cancel_queued" => call(
            sched,
            c"cancelQueued",
            &[
                id,
                entry,
                fields(p, &[("actor", actor), ("reason", b.get(c"reason")?)])?,
            ],
        )?,
        "insert_queued" => call(
            sched,
            c"insertQueued",
            &[id, entry, fields(p, &[("actor", actor)])?],
        )?,
        "reorder_queued" => call(
            sched,
            c"reorderQueued",
            &[
                id,
                entry,
                fields(
                    p,
                    &[
                        ("toIndex", coalesce(b.get(c"toIndex")?, null(p)?)?),
                        ("direction", coalesce(b.get(c"direction")?, null(p)?)?),
                        ("actor", actor),
                    ],
                )?,
            ],
        )?,
        "edit_queued" => call(
            sched,
            c"editQueued",
            &[
                id,
                entry,
                fields(p, &[("text", b.get(c"text")?), ("actor", actor)])?,
            ],
        )?,
        _ => call(
            sched,
            c"resolve",
            &[
                id,
                fields(
                    p,
                    &[
                        ("action", text(p, &name)?),
                        ("reason", b.get(c"reason")?),
                        ("actor", actor),
                        ("text", b.get(c"text")?),
                        (
                            "idempotencyKey",
                            or(
                                header(p, "Idempotency-Key")?,
                                or(b.get(c"idempotencyKey")?, null(p)?)?,
                            )?,
                        ),
                    ],
                )?,
            ],
        )?,
    };
    then(promise, p, after_change)
}
fn finish<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let name = s(p.get(c"action")?)?;
    let v = p.get(c"result")?;
    let missing = match name.as_str() {
        "cancel" => "session_not_found",
        n if n.ends_with("_queued") => "queued_entry_not_found",
        _ => "no_active_task",
    };
    let status = if name == "edit_queued"
        && !v.get(c"ok")?.truthy()?
        && v.get(c"code")?.is_string("queued_entry_text_required")?
    {
        400
    } else {
        result_status(v, missing)?
    };
    respond(p, status, v)
}
fn after_change<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let v = a[0];
    p.set(c"result", v)?;
    if !v.get(c"ok")?.truthy()? {
        return finish(p, a);
    }
    let d = deps(p)?;
    let id = id(p)?;
    match s(p.get(c"action")?)?.as_str() {
        "cancel" if callable(d.get(c"unstickBlocked")?)? => then(
            call(
                d,
                c"unstickBlocked",
                &[id, fields(p, &[("source", text(p, "manual_cancel")?)])?],
            )?,
            p,
            |p, a| {
                p.get(c"result")?.set(c"unstick", a[0])?;
                finish(p, a)
            },
        ),
        "cancel" | "reorder_queued" | "edit_queued" => finish(p, a),
        "insert_queued" => {
            p.set(c"tries", num(p, 0.)?)?;
            if callable(d.get(c"cancelActiveTurn")?)? {
                then(
                    call(
                        d,
                        c"cancelActiveTurn",
                        &[
                            id,
                            fields(
                                p,
                                &[
                                    ("source", text(p, "insert_queued")?),
                                    ("reason", text(p, "insert_queued")?),
                                ],
                            )?,
                        ],
                    )?,
                    p,
                    tick,
                )
            } else {
                tick(p, a)
            }
        }
        _ => then(call(runtime(p)?, c"tick", &[])?, p, finish),
    }
}
fn tick<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    then(call(runtime(p)?, c"tick", &[])?, p, |p, _| {
        then(call(scheduler(p)?, c"status", &[id(p)?])?, p, verify)
    })
}
fn verify<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let schedule = a[0];
    let entry = body(p)?.get(c"entryId")?;
    let active = schedule.optional(c"active")?;
    let mut queued = false;
    if !active.optional(c"entryId")?.equals(entry)? {
        let items = schedule.optional(c"queued")?;
        if items.truthy()? {
            items.for_each_while(|q| {
                queued = q.get(c"entryId")?.equals(entry)?;
                Ok(!queued)
            })?;
        }
    }
    if queued {
        let tries = p.get(c"tries")?.number()?;
        let escalated = p.get(c"escalated")?.truthy()?;
        if tries < 5. {
            p.set(c"tries", num(p, tries + 1.)?)?;
            return then(
                p.get(c"delay")?
                    .call_plain(&[num(p, if escalated { 300. } else { 500. })?])?,
                p,
                tick,
            );
        }
        let d = deps(p)?;
        if !escalated && callable(d.get(c"unstickBlocked")?)? {
            p.set(c"escalated", flag(p, true)?)?;
            p.set(c"tries", num(p, 0.)?)?;
            p.set(c"schedule", schedule)?;
            return then(
                call(
                    d,
                    c"unstickBlocked",
                    &[
                        id(p)?,
                        fields(
                            p,
                            &[
                                ("source", text(p, "insert_queued")?),
                                ("trusted", flag(p, true)?),
                            ],
                        )?,
                    ],
                )?,
                p,
                |p, a| {
                    p.get(c"result")?.set(c"unstick", a[0])?;
                    verify(p, &mut [p.get(c"schedule")?])
                },
            );
        }
    }
    let result = p.get(c"result")?;
    result.set(c"schedule", schedule)?;
    let outbox = runtime(p)?.get(c"outbox")?;
    let lookup = outbox.optional(c"get")?;
    let read = if lookup.nullish()? {
        undef(p)?
    } else {
        lookup.call(outbox, &[entry])?
    };
    then(read, p, |p, a| {
        let result = p.get(c"result")?;
        let active = result.get(c"schedule")?.optional(c"active")?;
        let state = a[0].optional(c"state")?;
        let started = state.is_string("delivered")?
            || active
                .optional(c"entryId")?
                .equals(body(p)?.get(c"entryId")?)?
                && active.get(c"startedAt")?.truthy()?;
        result.set(c"started", flag(p, started)?)?;
        if state.is_string("dead-letter")? || state.is_string("cancelled")? {
            result.set(c"ok", flag(p, false)?)?;
            result.set(c"code", text(p, "queue_delivery_failed")?)?;
            result.set(c"error", or(a[0].get(c"lastError")?, state)?)?;
            result.set(c"retryable", flag(p, false)?)?;
        }
        if !started {
            let d = deps(p)?;
            let reasons = if callable(d.get(c"busyReasons")?)? {
                call(d, c"busyReasons", &[id(p)?])?
            } else {
                array(p)?
            };
            result.set(c"holdReasons", reasons)?;
        }
        finish(p, a)
    })
}

use super::*;
fn public<'a>(s: L<'a>, r: L<'a>) -> Result<L<'a>> {
    if !r.truthy()? {
        return null(s);
    }
    let out = pick(
        r,
        &[
            c"id",
            c"shellId",
            c"sessionId",
            c"turnId",
            c"receiptId",
            c"fromTaskId",
            c"toTaskId",
            c"relation",
            c"mode",
            c"action",
            c"path",
            c"state",
            c"reason",
            c"createdAt",
        ],
    )?;
    out.set(
        c"fromTaskTitle",
        or!(
            optional(d(s)?, c"taskTitle", &[r.get(c"fromTaskId")?])?,
            null(s)?,
        )?,
    )?;
    out.set(
        c"toTaskTitle",
        or!(
            or!(
                optional(d(s)?, c"taskTitle", &[r.get(c"toTaskId")?])?,
                r.get(c"taskName")?,
            )?,
            null(s)?,
        )?,
    )?;
    out.set(c"hidden", flag(s, r.get(c"hidden")?.is_true()?)?)?;
    for k in [
        c"taskName",
        c"directoryHint",
        c"updatedAt",
        c"resolvedAt",
        c"deferredAt",
        c"queuedAt",
        c"apply",
        c"lastError",
    ] {
        out.set(k, or!(r.get(k)?, null(s)?)?)?;
    }
    for k in [c"revisions", c"queueAttempts"] {
        out.set(k, num(s, zero(r.get(k)?)?)?)?;
    }
    Ok(out)
}
fn announce<'a>(s: L<'a>, row: L<'a>, kind: &str, extra: bool) -> Result<()> {
    let notice = fields(
        s,
        &[
            ("decisionId", row.get(c"id")?),
            ("state", row.get(c"state")?),
            ("kind", text(s, kind)?),
        ],
    )?;
    if extra && row.get(c"directoryHint")?.truthy()? {
        notice.set(c"directoryHint", row.get(c"directoryHint")?)?;
    }
    if kind == "applied" {
        notice.set(c"toTaskId", row.get(c"toTaskId")?)?;
        notice.set(c"fromTaskId", row.get(c"fromTaskId")?)?;
    }
    if let Err(error) = optional(
        d(s)?,
        c"onAttributionChanged",
        &[row.get(c"sessionId")?, notice],
    ) {
        let e = caught(s, &error)?;
        warn(
            s,
            "[task-attribution] notification failed",
            e.get(c"message")?,
        )?;
    }
    Ok(())
}
fn open(row: L<'_>) -> Result<bool> {
    Ok(["pending", "unclassified", "deferred", "queued"]
        .contains(&fold_string(row.get(c"state")?)?.as_str()))
}
fn lookup<'a>(s: L<'a>, shell: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let r = get(s, "attr-decision", id)?;
    if !r.truthy()? || !r.get(c"shellId")?.equals(shell)? {
        return Err(failure(
            s,
            "attribution_decision_not_found",
            "Suggestion not found",
            404.,
        )?);
    }
    Ok(r)
}
fn apply_settle<'a>(f: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let s = frame_owner(f)?;
    let row = f.get(c"row")?;
    let identity = f.get(c"identity")?.truthy()?;
    let apply = if identity {
        fields(
            s,
            &[
                ("kind", text(s, "identity")?),
                ("taskId", a[0].get(c"taskId")?),
                ("clientMsgId", f.get(c"client")?),
            ],
        )?
    } else {
        fields(
            s,
            &[
                ("kind", text(s, "overlay")?),
                ("operationId", a[0].get(c"id")?),
                ("clientMsgId", f.get(c"client")?),
            ],
        )?
    };
    let next = patch(
        row,
        &[
            (
                "state",
                text(
                    s,
                    if identity || a[0].get(c"status")?.is_string("applied")? {
                        "applied"
                    } else {
                        "reverted"
                    },
                )?,
            ),
            ("resolvedAt", time(s)?),
            ("apply", apply),
        ],
    )?;
    f.set(c"next", next)?;
    let settled = transaction(s, f, |f, _| {
        let s = frame_owner(f)?;
        let row = f.get(c"next")?;
        set(s, "attr-decision", row.get(c"id")?, row)?;
        get(s, "attr-decision", row.get(c"id")?)
    })?;
    then(settled, s, |s, a| {
        announce(s, a[0], "applied", true)?;
        Ok(a[0])
    })
}
fn apply_row<'a>(s: L<'a>, row: L<'a>, client: L<'a>) -> Result<L<'a>> {
    let f = frame(
        s,
        &[
            ("row", row),
            ("client", client),
            (
                "identity",
                flag(s, row.get(c"path")?.is_string("identity")?)?,
            ),
        ],
    )?;
    let pending = async_result(s, || {
        if f.get(c"identity")?.truthy()? {
            let input = patch(
                pick(row, &[c"taskName", c"relatedTaskId"])?,
                &[("taskId", row.get(c"toTaskId")?)],
            )?;
            let result = call(
                d(s)?,
                c"settleAttribution",
                &[row.get(c"sessionId")?, row.get(c"receiptId")?, input],
            )?;
            if !result.optional(c"ok")?.truthy()? {
                return Err(fail(
                    s,
                    &fold_string(or!(
                        result.optional(c"code")?,
                        text(s, "attribution_not_applied")?,
                    )?)?,
                )?);
            }
            apply_settle(f, &mut [result])
        } else {
            let scope = optional(d(s)?, c"scopeOf", &[row.get(c"shellId")?])?;
            if !scope.truthy()? {
                return Err(failure(
                    s,
                    "task_shell_not_found",
                    "Task shell not found",
                    404.,
                )?);
            }
            let input = fields(
                s,
                &[
                    ("scope", scope),
                    ("clientMsgId", client),
                    ("turns", arr(s, &[pick(row, &[c"sessionId", c"turnId"])?])?),
                    ("target", fields(s, &[("taskId", row.get(c"toTaskId")?)])?),
                ],
            )?;
            then(
                call(d(s)?.get(c"operations")?, c"apply", &[input])?,
                f,
                apply_settle,
            )
        }
    })?;
    recover(pending, f, |f, a| {
        let s = frame_owner(f)?;
        let row = f.get(c"row")?;
        let next = patch(
            row,
            &[
                ("state", text(s, "failed")?),
                (
                    "lastError",
                    slice(string(a[0].get(c"message")?)?, 0., Some(200.))?,
                ),
            ],
        )?;
        set(s, "attr-decision", row.get(c"id")?, next)?;
        announce(s, next, "failed", false)?;
        Err(a[0].throw_error())
    })
}
fn response<'a>(s: L<'a>, action: L<'a>, row: L<'a>) -> Result<L<'a>> {
    fields(s, &[("action", action), ("decision", public(s, row)?)])
}
fn directory_hint<'a>(s: L<'a>, value: L<'a>, source: L<'a>, self_id: L<'a>) -> Result<L<'a>> {
    if !value.truthy()? || !object(value)? || value.is_array()? {
        return null(s);
    }
    let dir = call(
        string(or!(value.get(c"dirId")?, text(s, "")?)?)?,
        c"trim",
        &[],
    )?;
    let reason = slice(
        call(
            string(or!(value.get(c"reason")?, text(s, "")?)?)?,
            c"trim",
            &[],
        )?,
        0.,
        Some(240.),
    )?;
    let current = call(
        string(or!(source.optional(c"dirId")?, text(s, "")?)?)?,
        c"trim",
        &[],
    )?;
    if !dir.truthy()? || !reason.truthy()? || (current.truthy()? && current.equals(dir)?) {
        return null(s);
    }
    let told = find(rows(s, "attr-decision")?, |r| {
        Ok(!r.get(c"id")?.equals(self_id)?
            && r.get(c"fromTaskId")?.equals(source.get(c"id")?)?
            && !r.get(c"hidden")?.is_true()?
            && r.get(c"directoryHint")?.optional(c"dirId")?.equals(dir)?
            && ["pending", "deferred", "queued", "dismissed"]
                .contains(&fold_string(r.get(c"state")?)?.as_str()))
    })?;
    if told.truthy()? {
        null(s)
    } else {
        fields(s, &[("dirId", dir), ("reason", reason)])
    }
}
fn record<'a>(s: L<'a>, sid: L<'a>, receipt_id: L<'a>, input: L<'a>) -> Result<L<'a>> {
    async_result(s, || {
        let receipt = get(s, "receipt", receipt_id)?;
        let source = if receipt.truthy()? {
            get(s, "task", receipt.get(c"taskId")?)?
        } else {
            null(s)?
        };
        if !receipt.truthy()? || !source.truthy()? || !source.get(c"sessionId")?.equals(sid)? {
            return response(s, text(s, "none")?, null(s)?);
        }
        let policy = call(b(s, c"taskDomainHost")?, c"getAttributionModePolicy", &[])?;
        let plan = call(
            policy,
            c"planAttributionAction",
            &[fields(
                s,
                &[
                    ("mode", input.get(c"mode")?),
                    ("relation", input.get(c"relation")?),
                    ("targetTaskId", or!(input.get(c"taskId")?, null(s)?)?),
                    (
                        "currentTaskId",
                        or!(input.get(c"currentTaskId")?, source.get(c"id")?)?,
                    ),
                ],
            )?],
        )?;
        let id = id_hash(
            s,
            "dec_",
            arr(
                s,
                &[
                    receipt.get(c"shellId")?,
                    receipt_id,
                    or!(input.get(c"turnId")?, text(s, "")?)?,
                ],
            )?,
            32.,
        )?;
        let existing = get(s, "attr-decision", id)?;
        let hint = directory_hint(s, input.get(c"directoryHint")?, source, id)?;
        let row = fields(
            s,
            &[
                ("id", id),
                ("shellId", receipt.get(c"shellId")?),
                ("sessionId", sid),
                ("receiptId", receipt_id),
                ("turnId", or!(input.get(c"turnId")?, null(s)?)?),
                ("fromTaskId", source.get(c"id")?),
                ("taskName", or!(input.get(c"taskName")?, null(s)?)?),
                ("runId", or!(input.get(c"runId")?, null(s)?)?),
                (
                    "anchorMessageId",
                    or!(input.get(c"anchorMessageId")?, null(s)?)?,
                ),
            ],
        )?;
        if input.get(c"unclassified")?.is_true()? {
            if existing.truthy()?
                && !existing.get(c"state")?.is_string("failed")?
                && !existing.get(c"state")?.is_string("unclassified")?
            {
                return response(s, text(s, "none")?, existing);
            }
            let row = patch(
                row,
                &[
                    ("toTaskId", null(s)?),
                    ("relatedTaskId", null(s)?),
                    ("relation", null(s)?),
                    ("path", text(s, "none")?),
                    ("mode", plan.get(c"mode")?),
                    ("action", text(s, "suggest")?),
                    (
                        "reason",
                        or!(input.get(c"reason")?, text(s, "verdict_unavailable")?)?,
                    ),
                    ("hidden", flag(s, false)?),
                    ("state", text(s, "unclassified")?),
                    (
                        "createdAt",
                        or!(existing.optional(c"createdAt")?, time(s)?)?,
                    ),
                    ("updatedAt", time(s)?),
                    (
                        "revisions",
                        num(s, zero(existing.optional(c"revisions")?)?)?,
                    ),
                ],
            )?;
            set(s, "attr-decision", id, row)?;
            announce(s, row, "recorded", false)?;
            return response(s, text(s, "none")?, row);
        }
        let none = plan.get(c"action")?.is_string("none")?;
        if none && (!hint.truthy()? || plan.get(c"mode")?.is_string("off")?) {
            return response(s, text(s, "none")?, null(s)?);
        }
        if existing.truthy()?
            && !existing.get(c"state")?.is_string("failed")?
            && !existing.get(c"state")?.is_string("pending")?
        {
            return response(s, existing.get(c"action")?, existing);
        }
        let new_identity = input.get(c"relation")?.is_string("new")?;
        let action = if none {
            text(
                s,
                if plan.get(c"mode")?.is_string("shadow")? {
                    "record"
                } else {
                    "suggest"
                },
            )?
        } else {
            plan.get(c"action")?
        };
        let row = patch(
            row,
            &[
                (
                    "toTaskId",
                    if none {
                        null(s)?
                    } else {
                        plan.get(c"targetTaskId")?
                    },
                ),
                (
                    "relatedTaskId",
                    if none {
                        null(s)?
                    } else {
                        or!(input.get(c"relatedTaskId")?, null(s)?)?
                    },
                ),
                (
                    "relation",
                    text(s, if new_identity { "new" } else { "same" })?,
                ),
                (
                    "path",
                    text(
                        s,
                        if none {
                            "none"
                        } else if new_identity {
                            "identity"
                        } else {
                            "overlay"
                        },
                    )?,
                ),
                ("mode", plan.get(c"mode")?),
                ("action", action),
                (
                    "reason",
                    if none {
                        text(s, "directory_hint")?
                    } else {
                        plan.get(c"reason")?
                    },
                ),
                ("directoryHint", hint),
                ("hidden", flag(s, action.is_string("record")?)?),
                ("state", text(s, "pending")?),
                ("createdAt", time(s)?),
            ],
        )?;
        if existing.truthy()? || none {
            row.set(
                c"createdAt",
                or!(existing.optional(c"createdAt")?, row.get(c"createdAt")?)?,
            )?;
            row.set(c"updatedAt", time(s)?)?;
            row.set(
                c"revisions",
                num(
                    s,
                    if existing.truthy()? {
                        zero(existing.get(c"revisions")?)? + 1.
                    } else {
                        0.
                    },
                )?,
            )?;
        }
        set(s, "attr-decision", id, row)?;
        if !action.is_string("apply")? {
            if !none || !action.is_string("record")? {
                announce(s, row, "recorded", true)?;
            }
            return response(s, action, row);
        }
        then(
            apply_row(s, row, call(text(s, "auto_")?, c"concat", &[id])?)?,
            s,
            |s, a| response(s, text(s, "apply")?, a[0]),
        )
    })
}
fn queue<'a>(s: L<'a>, row: L<'a>, client: L<'a>) -> Result<L<'a>> {
    let queued = transaction(s, frame(s, &[("row", row), ("client", client)])?, |f, _| {
        let s = frame_owner(f)?;
        let row = f.get(c"row")?;
        let client = or!(
            or!(row.get(c"queueClientMsgId")?, f.get(c"client")?)?,
            call(text(s, "queued_")?, c"concat", &[row.get(c"id")?])?,
        )?;
        set(
            s,
            "attr-decision",
            row.get(c"id")?,
            patch(
                row,
                &[
                    ("state", text(s, "queued")?),
                    ("queuedAt", or!(row.get(c"queuedAt")?, time(s)?)?),
                    ("updatedAt", time(s)?),
                    ("queueAttempts", num(s, zero(row.get(c"queueAttempts")?)?)?),
                    ("queueClientMsgId", client),
                ],
            )?,
        )?;
        get(s, "attr-decision", row.get(c"id")?)
    })?;
    announce(s, queued, "queued", false)?;
    Ok(queued)
}
fn accept<'a>(s: L<'a>, shell: L<'a>, id: L<'a>, input: L<'a>) -> Result<L<'a>> {
    async_result(s, || {
        let row = lookup(s, shell, id)?;
        if row.get(c"state")?.is_string("applied")? {
            return public(s, row);
        }
        if !open(row)? {
            return Err(failure(
                s,
                "attribution_decision_resolved",
                "This suggestion is already resolved",
                409.,
            )?);
        }
        if row.get(c"path")?.is_string("none")? || !row.get(c"toTaskId")?.truthy()? {
            return Err(failure(
                s,
                "attribution_verdict_unavailable",
                "This verdict has no target; classify the turn again",
                409.,
            )?);
        }
        let client = input.get(c"clientMsgId")?;
        if !valid_id(client)? {
            return Err(failure(s, "invalid_input", "invalid clientMsgId", 400.)?);
        }
        let pending = call(s.get(c"flights")?, c"get", &[row.get(c"id")?])?;
        if pending.truthy()? {
            return then(
                pending,
                frame(s, &[("shell", shell), ("id", id)])?,
                |f, _| {
                    public(
                        frame_owner(f)?,
                        lookup(frame_owner(f)?, f.get(c"shell")?, f.get(c"id")?)?,
                    )
                },
            );
        }
        let run = async_result(s, || {
            if optional(
                d(s)?,
                c"isTurnBusy",
                &[row.get(c"sessionId")?, row.get(c"turnId")?],
            )?
            .is_true()?
            {
                return public(s, queue(s, row, client)?);
            }
            let sh = get(s, "shell", shell)?;
            let target = get(s, "task", row.get(c"toTaskId")?)?;
            if target.optional(c"dirId")?.truthy()?
                && sh.optional(c"dirId")?.truthy()?
                && !target.get(c"dirId")?.equals(sh.get(c"dirId")?)?
            {
                return Err(fail(s, "project_mismatch")?);
            }
            then(apply_row(s, row, client)?, s, |s, a| public(s, a[0]))
        })?;
        flight(s, row.get(c"id")?, run)
    })
}
fn drain_next<'a>(f: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let s = frame_owner(f)?;
    let rows = f.get(c"rows")?;
    let mut i = f.get(c"index")?.number()? as u32;
    while (i as usize) < length(rows)? {
        let row = rows.element(i)?;
        i += 1;
        f.set(c"index", num(f, i as f64)?)?;
        f.set(c"row", row)?;
        if time(s)?.number()? - zero(row.get(c"queuedAt")?)? > 86400000. {
            let failed = patch(
                row,
                &[
                    ("state", text(s, "failed")?),
                    ("resolvedAt", time(s)?),
                    ("lastError", text(s, "queued_expired")?),
                ],
            )?;
            set(s, "attr-decision", row.get(c"id")?, failed)?;
            announce(s, failed, "failed", false)?;
            f.set(c"expired", num(f, f.get(c"expired")?.number()? + 1.)?)?;
            continue;
        }
        if call(s.get(c"flights")?, c"has", &[row.get(c"id")?])?.truthy()?
            || optional(
                d(s)?,
                c"isTurnBusy",
                &[row.get(c"sessionId")?, row.get(c"turnId")?],
            )?
            .is_true()?
        {
            continue;
        }
        let run = apply_row(
            s,
            row,
            or!(
                row.get(c"queueClientMsgId")?,
                call(text(s, "queued_")?, c"concat", &[row.get(c"id")?])?,
            )?,
        )?;
        let pending = flight(s, row.get(c"id")?, run)?;
        let pending = then(pending, f, |f, _| {
            f.set(c"applied", num(f, f.get(c"applied")?.number()? + 1.)?)?;
            undef(f)
        })?;
        let pending = recover(pending, f, |f, a| {
            let s = frame_owner(f)?;
            let row = f.get(c"row")?;
            let code = a[0].optional(c"code")?;
            if code.is_string("turn_busy")? || code.is_string("task_switching")? {
                let current = get(s, "attr-decision", row.get(c"id")?)?;
                if current.optional(c"state")?.is_string("failed")? {
                    set(
                        s,
                        "attr-decision",
                        row.get(c"id")?,
                        patch(
                            current,
                            &[
                                ("state", text(s, "queued")?),
                                ("lastError", null(s)?),
                                (
                                    "queueAttempts",
                                    num(s, zero(current.get(c"queueAttempts")?)? + 1.)?,
                                ),
                            ],
                        )?,
                    )?;
                }
            } else {
                warn(
                    s,
                    "[task-attribution] queued apply failed",
                    or!(code, a[0].get(c"message")?)?,
                )?;
            }
            undef(s)
        })?;
        return then(pending, f, drain_next);
    }
    pick(f, &[c"applied", c"expired"])
}
fn drain(s: L<'_>) -> Result<L<'_>> {
    async_result(s, || {
        drain_next(
            frame(
                s,
                &[
                    (
                        "rows",
                        filter(rows(s, "attr-decision")?, |r| {
                            r.get(c"state")?.is_string("queued")
                        })?,
                    ),
                    ("index", num(s, 0.)?),
                    ("applied", num(s, 0.)?),
                    ("expired", num(s, 0.)?),
                ],
            )?,
            &mut [],
        )
    })
}
fn resolve<'a>(s: L<'a>, shell: L<'a>, id: L<'a>, defer: bool) -> Result<L<'a>> {
    let row = lookup(s, shell, id)?;
    let state = if defer { "deferred" } else { "dismissed" };
    if row.get(c"state")?.is_string(state)? {
        return public(s, row);
    }
    if !open(row)? {
        return Err(failure(
            s,
            "attribution_decision_resolved",
            "This suggestion is already resolved",
            409.,
        )?);
    }
    let next = patch(
        row,
        &[
            ("state", text(s, state)?),
            (if defer { "deferredAt" } else { "resolvedAt" }, time(s)?),
        ],
    )?;
    set(s, "attr-decision", id, next)?;
    announce(s, next, state, false)?;
    public(s, get(s, "attr-decision", id)?)
}
fn undo<'a>(s: L<'a>, shell: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let row = lookup(s, shell, id)?;
    if row.get(c"state")?.is_string("reverted")? {
        return public(s, row);
    }
    if !row.get(c"state")?.is_string("applied")? || !row.get(c"apply")?.truthy()? {
        return Err(failure(
            s,
            "attribution_decision_not_applied",
            "Nothing to undo",
            409.,
        )?);
    }
    if row.get(c"apply")?.get(c"kind")?.is_string("overlay")? {
        let ops = d(s)?.get(c"operations")?;
        let op = call(ops, c"get", &[row.get(c"apply")?.get(c"operationId")?])?;
        if !op.get(c"status")?.is_string("reverted")? {
            call(
                ops,
                c"undo",
                &[fields(
                    s,
                    &[
                        ("operationId", op.get(c"id")?),
                        (
                            "clientMsgId",
                            call(text(s, "undo_")?, c"concat", &[row.get(c"id")?])?,
                        ),
                    ],
                )?],
            )?;
        }
    } else {
        let restored = optional(
            d(s)?,
            c"restoreSettledCursor",
            &[shell, pick(row, &[c"fromTaskId", c"toTaskId"])?],
        )?;
        if !restored.optional(c"ok")?.is_true()? {
            return Err(failure(
                s,
                &fold_string(or!(
                    restored.optional(c"code")?,
                    text(s, "attribution_undo_conflict")?,
                )?)?,
                "The conversation moved on; this change cannot be undone",
                409.,
            )?);
        }
    }
    let next = patch(
        row,
        &[("state", text(s, "reverted")?), ("resolvedAt", time(s)?)],
    )?;
    set(s, "attr-decision", row.get(c"id")?, next)?;
    announce(s, next, "reverted", false)?;
    public(s, get(s, "attr-decision", row.get(c"id")?)?)
}
pub(super) fn create<'a>(p: L<'a>, deps: L<'a>) -> Result<L<'a>> {
    let s = state(p, deps)?;
    defaulted_methods(
        s,
        &[
            ("record", 2, 3, |s, a| {
                record(s, a[0], a[1], default_object(a[2])?)
            }),
            ("publicDecision", 1, 1, |s, a| public(s, a[0])),
            ("list", 1, 2, |s, a| {
                let o = default_object(a[1])?;
                map(
                    sort_newest(
                        filter(rows(s, "attr-decision")?, |r| {
                            Ok(r.get(c"shellId")?.equals(a[0])?
                                && (o.get(c"includeHidden")?.truthy()?
                                    || !r.get(c"hidden")?.is_true()?))
                        })?,
                        "createdAt",
                    )?,
                    |r| public(s, r),
                )
            }),
            ("accept", 2, 3, |s, a| {
                accept(s, a[0], a[1], default_object(a[2])?)
            }),
            ("dismiss", 2, 2, |s, a| resolve(s, a[0], a[1], false)),
            ("defer", 2, 2, |s, a| resolve(s, a[0], a[1], true)),
            ("undo", 2, 2, |s, a| undo(s, a[0], a[1])),
            ("drain", 0, 0, |s, _| drain(s)),
            ("start", 0, 1, |s, a| {
                let first = recover(drain(s)?, s, |s, _| undef(s))?;
                if !s.get(c"timer")?.truthy()? {
                    let n = zero(with_default(a[0], num(s, 5000.)?)?)?;
                    start_timer(
                        s,
                        num(s, (if n == 0. { 5000. } else { n }).max(1000.))?,
                        |s, _| {
                            ignored(s, || drain(s))?;
                            undef(s)
                        },
                    )?;
                }
                Ok(first)
            }),
            ("stop", 0, 0, |s, _| stop_timer(s)),
        ],
    )
}
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    fields(
        p,
        &[
            (
                "createAttributionDecisions",
                function(p, "createAttributionDecisions", 1, 1, |p, a| {
                    create(p, a[0])
                })?,
            ),
            ("QUEUE_TTL_MS", num(p, 86400000.)?),
        ],
    )
}

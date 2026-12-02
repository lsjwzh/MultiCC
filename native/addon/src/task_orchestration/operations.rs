use super::*;
fn op_key<'a>(s: L<'a>, shell: L<'a>, client: L<'a>) -> Result<L<'a>> {
    id_hash(s, "op_", arr(s, &[shell, client])?, 40.)
}
fn overlay_get<'a>(s: L<'a>, session: L<'a>, turn: L<'a>) -> Result<L<'a>> {
    if !session.truthy()? || !turn.truthy()? {
        return null(s);
    }
    let v = get(s, "turn-attr", key_pair(session, turn)?)?;
    if v.truthy()? && v.get(c"taskId")?.kind()? == sys::ValueType::napi_string {
        Ok(v)
    } else {
        null(s)
    }
}
fn overlay(s: L<'_>) -> Result<L<'_>> {
    methods(
        s,
        &[
            ("get", 2, |s, a| overlay_get(s, a[0], a[1])),
            ("apply", 1, |s, a| {
                if !a[0].is_array()? {
                    return Ok(a[0]);
                }
                map(a[0], |m| {
                    if !m.truthy()? || !object(m)? {
                        return Ok(m);
                    }
                    let e = overlay_get(
                        s,
                        or!(m.get(c"sourceSessionId")?, m.get(c"sessionId")?)?,
                        m.get(c"turnId")?,
                    )?;
                    if !e.truthy()? {
                        return Ok(m);
                    }
                    patch(
                        m,
                        &[
                            ("taskId", e.get(c"taskId")?),
                            (
                                "taskName",
                                coalesce!(e.get(c"taskName")?, m.get(c"taskName")?)?,
                            ),
                            (
                                "attributionOperationId",
                                or!(e.get(c"operationId")?, null(s)?)?,
                            ),
                            ("attributionOverridden", flag(s, true)?),
                        ],
                    )
                })
            }),
        ],
    )
}
fn normalized_target(v: L<'_>) -> Result<L<'_>> {
    let raw = v.optional(c"taskId")?;
    let id = if raw.kind()? == sys::ValueType::napi_string {
        call(raw, c"trim", &[])?
    } else {
        text(v, "")?
    };
    if !id.truthy()? || length(id)? > 200 {
        return Err(failure(
            v,
            "invalid_target",
            "a linked target task is required",
            400.,
        )?);
    }
    fields(v, &[("taskId", id)])
}
fn sessions(scope: L<'_>) -> Result<L<'_>> {
    let raw = scope.optional(c"sessionIds")?;
    let ids = if raw.is_array()? {
        filter(raw, |v| {
            Ok(v.kind()? == sys::ValueType::napi_string && v.truthy()?)
        })?
    } else {
        array(scope)?
    };
    if length(ids)? == 0 {
        return Err(failure(
            scope,
            "scope_incomplete",
            "This conversation is not scoped to a task shell",
            409.,
        )?);
    }
    Ok(ids)
}
fn conflict<'a>(
    s: L<'a>,
    code: &str,
    message: &str,
    status: f64,
    conflicts: L<'a>,
) -> Result<napi::Error> {
    let e = error_value(s, message)?;
    e.set(c"code", text(s, code)?)?;
    e.set(c"status", num(s, status)?)?;
    e.set(c"conflicts", conflicts)?;
    Ok(e.throw_error())
}
fn resolve_turns<'a>(s: L<'a>, scope: L<'a>, input: L<'a>) -> Result<L<'a>> {
    let range = input.get(c"range")?;
    let turns = if range.truthy()? {
        let clean = |k: &CStr| -> Result<L<'a>> {
            let v = range.optional(k)?;
            if v.kind()? == sys::ValueType::napi_string {
                call(v, c"trim", &[])
            } else {
                text(s, "")
            }
        };
        let sid = clean(c"sessionId")?;
        let from = clean(c"fromTurnId")?;
        let to = clean(c"toTurnId")?;
        if !sid.truthy()?
            || !from.truthy()?
            || !to.truthy()?
            || !callable(d(s)?.get(c"turnOrderOf")?)?
        {
            return Err(failure(
                s,
                "invalid_range",
                "a session and both turn ends are required",
                400.,
            )?);
        }
        if !has(sessions(scope)?, sid)? {
            return Err(conflict(
                s,
                "task_not_linked",
                "Turns outside this conversation cannot be re-attributed",
                403.,
                arr(
                    s,
                    &[fields(
                        s,
                        &[
                            ("sessionId", sid),
                            ("turnId", to),
                            ("reason", text(s, "outside_conversation")?),
                        ],
                    )?],
                )?,
            )?);
        }
        let ordered = filter(empty_or(dep(s, c"turnOrderOf", &[sid])?)?, |v| {
            Ok(v.kind()? == sys::ValueType::napi_string && v.truthy()?)
        })?;
        let start = call(ordered, c"indexOf", &[from])?.number()?;
        let end = call(ordered, c"indexOf", &[to])?.number()?;
        if start < 0. || end < 0. {
            return Err(failure(
                s,
                "range_not_found",
                "A selected turn is no longer part of this conversation",
                409.,
            )?);
        }
        let turns = map(
            slice(ordered, start.min(end), Some(start.max(end) + 1.))?,
            |id| fields(s, &[("sessionId", sid), ("turnId", id)]),
        )?;
        if length(turns)? > 500 {
            let e = error_value(s, "This range is too long to change in one step")?;
            e.set(c"code", text(s, "range_too_large")?)?;
            e.set(c"status", num(s, 409.)?)?;
            e.set(
                c"detail",
                fields(
                    s,
                    &[("turns", turns.get(c"length")?), ("max", num(s, 500.)?)],
                )?,
            )?;
            return Err(e.throw_error());
        }
        turns
    } else {
        let turns = input.get(c"turns")?;
        if !turns.is_array()? || length(turns)? == 0 || length(turns)? > 50 {
            return Err(failure(
                s,
                "invalid_turns",
                "turns must contain 1-50 entries",
                400.,
            )?);
        }
        let seen = array(s)?;
        map(turns, |raw| {
            let clean = |k: &CStr| -> Result<L<'a>> {
                let v = raw.optional(k)?;
                if v.kind()? == sys::ValueType::napi_string {
                    call(v, c"trim", &[])
                } else {
                    text(s, "")
                }
            };
            let sid = clean(c"sessionId")?;
            let turn = clean(c"turnId")?;
            if !sid.truthy()? || !turn.truthy()? || length(sid)? > 200 || length(turn)? > 200 {
                return Err(failure(s, "invalid_turns", "invalid turn reference", 400.)?);
            }
            let key = key_pair(sid, turn)?;
            if has(seen, key)? {
                return Err(failure(
                    s,
                    "invalid_turns",
                    "duplicate turn reference",
                    400.,
                )?);
            }
            push(seen, key)?;
            fields(s, &[("sessionId", sid), ("turnId", turn)])
        })?
    };
    let allowed = sessions(scope)?;
    let outside = map(
        filter(turns, |r| Ok(!has(allowed, r.get(c"sessionId")?)?))?,
        |r| patch(r, &[("reason", text(s, "outside_conversation")?)]),
    )?;
    if length(outside)? > 0 {
        return Err(conflict(
            s,
            "task_not_linked",
            "Turns outside this conversation cannot be re-attributed",
            403.,
            outside,
        )?);
    }
    Ok(turns)
}
fn current<'a>(s: L<'a>, sid: L<'a>, turn: L<'a>) -> Result<L<'a>> {
    if callable(d(s)?.get(c"effectiveTaskOf")?)? {
        let v = dep(s, c"effectiveTaskOf", &[sid, turn])?;
        if !v.undefined()? {
            return Ok(v);
        }
    }
    or!(overlay_get(s, sid, turn)?.optional(c"taskId")?, null(s)?)
}
fn missing<'a>(s: L<'a>, turns: L<'a>) -> Result<L<'a>> {
    if !callable(d(s)?.get(c"effectiveTaskOf")?)? {
        return array(s);
    }
    map(
        filter(turns, |r| {
            current(s, r.get(c"sessionId")?, r.get(c"turnId")?)?.equals(null(s)?)
        })?,
        |r| patch(r, &[("reason", text(s, "turn_not_found")?)]),
    )
}
fn effects<'a>(s: L<'a>, turns: L<'a>, target: L<'a>) -> Result<L<'a>> {
    map(turns, |r| {
        let from = current(s, r.get(c"sessionId")?, r.get(c"turnId")?)?;
        let to = target.get(c"taskId")?;
        patch(
            r,
            &[
                ("fromTaskId", from),
                ("toTaskId", to),
                ("changed", flag(s, !from.equals(to)?)?),
            ],
        )
    })
}
fn busy_sync<'a>(s: L<'a>, turns: L<'a>) -> Result<L<'a>> {
    map(
        filter(turns, |r| {
            optional_plain(
                d(s)?,
                c"isTurnBusy",
                &[r.get(c"sessionId")?, r.get(c"turnId")?],
            )?
            .is_true()
        })?,
        |r| patch(r, &[("reason", text(s, "turn_busy")?)]),
    )
}
fn busy_async<'a>(s: L<'a>, turns: L<'a>) -> Result<L<'a>> {
    let ids = unique(map(turns, |r| r.get(c"sessionId"))?)?;
    let calls = map(ids, |id| {
        async_result(s, || dep(s, c"readCurrentTurn", &[id]))
    })?;
    then(
        call(s.global()?.get(c"Promise")?, c"all", &[calls])?,
        frame(s, &[("ids", ids), ("turns", turns)])?,
        |f, a| {
            let ids = f.get(c"ids")?;
            let values = a[0];
            map(
                filter(f.get(c"turns")?, |r| {
                    let i = call(ids, c"indexOf", &[r.get(c"sessionId")?])?.number()? as u32;
                    values.element(i)?.equals(r.get(c"turnId")?)
                })?,
                |r| patch(r, &[("reason", text(f, "turn_busy")?)]),
            )
        },
    )
}
fn public(record: L<'_>) -> Result<L<'_>> {
    if !record.truthy()? {
        return null(record);
    }
    let out = pick(
        record,
        &[
            c"id",
            c"kind",
            c"shellId",
            c"status",
            c"clientMsgId",
            c"targetTaskId",
        ],
    )?;
    for k in [
        c"previous",
        c"turns",
        c"effects",
        c"appliedAt",
        c"queuedAt",
        c"resolvedAt",
        c"undoneAt",
        c"lastError",
    ] {
        out.set(k, or!(record.get(k)?, null(record)?)?)?;
    }
    out.set(c"blocked", empty_or(record.get(c"blocked")?)?)?;
    out.set(c"createdAt", record.get(c"createdAt")?)?;
    Ok(out)
}
fn preview_result<'a>(f: L<'a>, busy: L<'a>) -> Result<L<'a>> {
    let s = frame_owner(f)?;
    let scope = f.get(c"scope")?;
    let turns = f.get(c"turns")?;
    let target = f.get(c"target")?;
    let revision = dep(s, c"revisionOf", &[scope])?;
    let blocked = call(missing(s, turns)?, c"concat", &[busy])?;
    let effects = effects(s, turns, target)?;
    fields(
        s,
        &[
            (
                "previewToken",
                hash(
                    s,
                    fields(
                        s,
                        &[
                            ("shellId", scope.get(c"shellId")?),
                            ("revision", revision),
                            ("turns", turns),
                            ("target", target),
                        ],
                    )?,
                )?,
            ),
            ("shellId", scope.get(c"shellId")?),
            ("scopeRevision", revision),
            ("target", target),
            ("effects", effects),
            ("blocked", blocked),
            (
                "changed",
                filter(effects, |v| v.get(c"changed")?.truthy())?.get(c"length")?,
            ),
            (
                "capabilities",
                fields(s, &[("applicable", flag(s, length(blocked)? == 0)?)])?,
            ),
        ],
    )
}
fn preview<'a>(s: L<'a>, input: L<'a>) -> Result<L<'a>> {
    let scope = input.get(c"scope")?;
    let turns = resolve_turns(s, scope, input)?;
    let f = frame(
        s,
        &[
            ("scope", scope),
            ("turns", turns),
            ("target", normalized_target(input.get(c"target")?)?),
        ],
    )?;
    if d(s)?.get(c"readCurrentTurn")?.truthy()? {
        then(busy_async(s, turns)?, f, |f, a| preview_result(f, a[0]))
    } else {
        preview_result(f, busy_sync(s, turns)?)
    }
}
fn apply_write<'a>(f: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let s = frame_owner(f)?;
    let input = f.get(c"input")?;
    let turns = f.get(c"turns")?;
    let target = f.get(c"target")?;
    let existing = f.get(c"existing")?;
    let key = f.get(c"key")?;
    let effects = effects(s, turns, target)?;
    let previous = map(effects, |r| {
        let from = r.get(c"fromTaskId")?;
        fields(
            s,
            &[
                ("sessionId", r.get(c"sessionId")?),
                ("turnId", r.get(c"turnId")?),
                ("taskId", coalesce!(from, null(s)?)?),
                (
                    "taskName",
                    if from.truthy()? {
                        or!(optional_plain(d(s)?, c"taskTitle", &[from])?, null(s)?)?
                    } else {
                        null(s)?
                    },
                ),
            ],
        )
    })?;
    let record = fields(
        s,
        &[
            ("id", or!(input.get(c"operationId")?, key)?),
            ("shellId", input.get(c"scope")?.get(c"shellId")?),
            ("kind", text(s, "assign")?),
            ("status", text(s, "applied")?),
            ("clientMsgId", input.get(c"clientMsgId")?),
            ("fingerprint", f.get(c"fingerprint")?),
            ("targetTaskId", target.get(c"taskId")?),
            ("previous", previous),
            ("effects", effects),
            (
                "createdAt",
                or!(existing.optional(c"createdAt")?, time(s)?)?,
            ),
            ("queuedAt", or!(existing.optional(c"queuedAt")?, null(s)?)?),
            ("appliedAt", time(s)?),
        ],
    )?;
    f.set(c"record", record)?;
    transaction(s, f, |f, _| {
        let s = frame_owner(f)?;
        let current = get(s, "task-op", f.get(c"key")?)?;
        if f.get(c"existing")?
            .optional(c"status")?
            .is_string("queued")?
            && !current.optional(c"status")?.is_string("queued")?
        {
            return Err(failure(
                s,
                "operation_cancelled",
                "This queued change was withdrawn",
                409.,
            )?);
        }
        let record = f.get(c"record")?;
        let target = f.get(c"target")?.get(c"taskId")?;
        for r in list(record.get(c"effects")?)? {
            set(
                s,
                "turn-attr",
                key_pair(r.get(c"sessionId")?, r.get(c"turnId")?)?,
                fields(
                    s,
                    &[
                        ("sessionId", r.get(c"sessionId")?),
                        ("turnId", r.get(c"turnId")?),
                        ("taskId", target),
                        (
                            "taskName",
                            or!(optional_plain(d(s)?, c"taskTitle", &[target])?, null(s)?)?,
                        ),
                        ("operationId", record.get(c"id")?),
                        ("updatedAt", time(s)?),
                    ],
                )?,
            )?;
        }
        set(s, "task-op", f.get(c"key")?, record)?;
        undef(s)
    })?;
    public(record)
}
fn apply_checked<'a>(f: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let s = frame_owner(f)?;
    let input = f.get(c"input")?;
    let scope = input.get(c"scope")?;
    let turns = f.get(c"turns")?;
    let target = f.get(c"target")?;
    let existing = f.get(c"existing")?;
    let revision = dep(s, c"revisionOf", &[scope])?;
    let expected = input.get(c"expectedRevision")?;
    if expected.truthy()? && !expected.equals(revision)? {
        return Err(failure(
            s,
            "scope_revision_conflict",
            "The conversation changed since this change was previewed",
            409.,
        )?);
    }
    if length(a[0])? > 0 {
        if input.get(c"queue")?.is_true()? {
            if existing.optional(c"status")?.is_string("queued")? {
                return public(existing);
            }
            let row = fields(
                s,
                &[
                    ("id", or!(existing.optional(c"id")?, f.get(c"key")?)?),
                    ("shellId", scope.get(c"shellId")?),
                    ("kind", text(s, "assign")?),
                    ("status", text(s, "queued")?),
                    ("clientMsgId", input.get(c"clientMsgId")?),
                    ("fingerprint", f.get(c"fingerprint")?),
                    ("targetTaskId", target.get(c"taskId")?),
                    ("turns", turns),
                    ("blocked", a[0]),
                    (
                        "createdAt",
                        or!(existing.optional(c"createdAt")?, time(s)?)?,
                    ),
                    ("queuedAt", time(s)?),
                ],
            )?;
            set(s, "task-op", f.get(c"key")?, row)?;
            return public(row);
        }
        return Err(failure(
            s,
            "turn_busy",
            "Wait for the running turn to finish before changing its attribution",
            409.,
        )?);
    }
    if length(missing(s, turns)?)? > 0 {
        return Err(failure(
            s,
            "turn_not_found",
            "A referenced turn does not exist in this conversation",
            404.,
        )?);
    }
    let token = input.get(c"previewToken")?;
    if token.truthy()?
        && !token.equals(hash(
            s,
            fields(
                s,
                &[
                    ("shellId", scope.get(c"shellId")?),
                    ("revision", revision),
                    ("turns", turns),
                    ("target", target),
                ],
            )?,
        )?)?
    {
        return Err(failure(
            s,
            "preview_stale",
            "The preview is no longer current; preview again",
            409.,
        )?);
    }
    then(
        optional_plain(d(s)?, c"resolveTarget", &[scope, target.get(c"taskId")?])?,
        f,
        apply_write,
    )
}
fn apply<'a>(s: L<'a>, input: L<'a>) -> Result<L<'a>> {
    async_result(s, || {
        let client = input.get(c"clientMsgId")?;
        if !valid_id(client)? {
            return Err(failure(s, "invalid_input", "invalid clientMsgId", 400.)?);
        }
        let scope = input.get(c"scope")?;
        let turns = resolve_turns(s, scope, input)?;
        let target = normalized_target(input.get(c"target")?)?;
        let key = op_key(s, scope.get(c"shellId")?, client)?;
        let fingerprint = hash(s, fields(s, &[("turns", turns), ("target", target)])?)?;
        let pending = call(s.get(c"flights")?, c"get", &[key])?;
        if pending.truthy()? {
            return then(pending, frame(s, &[("key", key)])?, |f, _| {
                public(get(frame_owner(f)?, "task-op", f.get(c"key")?)?)
            });
        }
        let existing = get(s, "task-op", key)?;
        if existing.truthy()? && !existing.get(c"fingerprint")?.equals(fingerprint)? {
            return Err(failure(
                s,
                "idempotency_conflict",
                "This operation id was used for a different change",
                409.,
            )?);
        }
        if existing.optional(c"status")?.is_string("applied")?
            || existing.optional(c"status")?.is_string("reverted")?
        {
            return public(existing);
        }
        let f = frame(
            s,
            &[
                ("input", input),
                ("turns", turns),
                ("target", target),
                ("key", key),
                ("fingerprint", fingerprint),
                ("existing", existing),
            ],
        )?;
        let pending = async_result(s, || {
            if d(s)?.get(c"readCurrentTurn")?.truthy()? {
                then(busy_async(s, turns)?, f, apply_checked)
            } else {
                apply_checked(f, &mut [busy_sync(s, turns)?])
            }
        })?;
        flight(s, key, pending)
    })
}
fn by_id<'a>(s: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let row = find(rows(s, "task-op")?, |r| r.get(c"id")?.equals(id))?;
    if !row.truthy()? {
        return Err(failure(s, "operation_not_found", "Change not found", 404.)?);
    }
    Ok(row)
}
fn undo<'a>(s: L<'a>, input: L<'a>) -> Result<L<'a>> {
    let record = by_id(s, input.get(c"operationId")?)?;
    if !record.get(c"status")?.is_string("applied")? {
        return Err(failure(
            s,
            "operation_not_applied",
            "This change is not applied",
            409.,
        )?);
    }
    let client = string(or!(input.get(c"clientMsgId")?, text(s, "")?)?)?;
    if !valid_id(client)? {
        return Err(failure(s, "invalid_input", "invalid clientMsgId", 400.)?);
    }
    let conflicts = map(
        filter(record.get(c"previous")?, |r| {
            let current = get(
                s,
                "turn-attr",
                key_pair(r.get(c"sessionId")?, r.get(c"turnId")?)?,
            )?;
            if or!(current.optional(c"operationId")?, null(s)?)?.equals(record.get(c"id")?)? {
                return Ok(false);
            }
            Ok(!(r.get(c"taskId")?.nullish()? && !current.truthy()?))
        })?,
        |r| {
            fields(
                s,
                &[
                    ("sessionId", r.get(c"sessionId")?),
                    ("turnId", r.get(c"turnId")?),
                    ("reason", text(s, "changed_after_operation")?),
                ],
            )
        },
    )?;
    if length(conflicts)? > 0 {
        return Err(conflict(
            s,
            "undo_conflict",
            "These turns changed after this operation",
            409.,
            conflicts,
        )?);
    }
    transaction(
        s,
        frame(
            s,
            &[("record", record), ("client", input.get(c"clientMsgId")?)],
        )?,
        |f, _| {
            let s = frame_owner(f)?;
            let record = f.get(c"record")?;
            for r in list(record.get(c"previous")?)? {
                let key = key_pair(r.get(c"sessionId")?, r.get(c"turnId")?)?;
                if r.get(c"taskId")?.nullish()? {
                    if get(s, "turn-attr", key)?
                        .optional(c"operationId")?
                        .equals(record.get(c"id")?)?
                    {
                        remove(s, "turn-attr", key)?;
                    }
                } else {
                    set(
                        s,
                        "turn-attr",
                        key,
                        fields(
                            s,
                            &[
                                ("sessionId", r.get(c"sessionId")?),
                                ("turnId", r.get(c"turnId")?),
                                ("taskId", r.get(c"taskId")?),
                                (
                                    "taskName",
                                    or!(
                                        or!(
                                            r.get(c"taskName")?,
                                            optional_plain(
                                                d(s)?,
                                                c"taskTitle",
                                                &[r.get(c"taskId")?]
                                            )?,
                                        )?,
                                        null(s)?,
                                    )?,
                                ),
                                (
                                    "operationId",
                                    call(text(s, "undo:")?, c"concat", &[record.get(c"id")?])?,
                                ),
                                ("updatedAt", time(s)?),
                            ],
                        )?,
                    )?;
                }
            }
            set(
                s,
                "task-op",
                op_key(s, record.get(c"shellId")?, record.get(c"clientMsgId")?)?,
                patch(
                    record,
                    &[
                        ("status", text(s, "reverted")?),
                        ("undoneAt", time(s)?),
                        ("undoClientMsgId", f.get(c"client")?),
                    ],
                )?,
            )?;
            undef(s)
        },
    )?;
    public(by_id(s, input.get(c"operationId")?)?)
}
fn increment(f: L<'_>, key: &CStr) -> Result<()> {
    f.get(c"result")?
        .set(key, num(f, f.get(c"result")?.get(key)?.number()? + 1.)?)
}
fn drain_next<'a>(f: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let s = frame_owner(f)?;
    let queue = f.get(c"rows")?;
    let mut index = f.get(c"index")?.number()? as u32;
    while (index as usize) < length(queue)? {
        let row = queue.element(index)?;
        index += 1;
        f.set(c"index", num(f, index as f64)?)?;
        f.set(c"record", row)?;
        let key = row.get(c"id")?;
        if time(s)?.number()? - zero(row.get(c"queuedAt")?)? > 86400000. {
            set(
                s,
                "task-op",
                key,
                patch(
                    row,
                    &[
                        ("status", text(s, "queued_expired")?),
                        ("resolvedAt", time(s)?),
                        ("lastError", text(s, "queued_expired")?),
                    ],
                )?,
            )?;
            increment(f, c"expired")?;
            continue;
        }
        if call(s.get(c"flights")?, c"has", &[key])?.truthy()? {
            increment(f, c"waiting")?;
            continue;
        }
        let attempt = async_result(s, || {
            let missing = missing(s, empty_or(row.get(c"turns")?)?)?;
            f.set(c"missing", missing)?;
            if length(missing)? == 0 && callable(d(s)?.get(c"scopeOf")?)? {
                apply(
                    s,
                    fields(
                        s,
                        &[
                            ("scope", dep(s, c"scopeOf", &[row.get(c"shellId")?])?),
                            ("clientMsgId", row.get(c"clientMsgId")?),
                            ("turns", row.get(c"turns")?),
                            (
                                "target",
                                fields(s, &[("taskId", row.get(c"targetTaskId")?)])?,
                            ),
                        ],
                    )?,
                )
            } else {
                undef(s)
            }
        })?;
        let handled = then(attempt, f, |f, a| {
            let s = frame_owner(f)?;
            let row = f.get(c"record")?;
            let key = row.get(c"id")?;
            if !a[0].undefined()? {
                increment(f, c"applied")?;
                let effects = empty_or(get(s, "task-op", key)?.optional(c"effects")?)?;
                let ids = unique(filter(map(effects, |r| r.get(c"sessionId"))?, |v| {
                    v.truthy()
                })?)?;
                for id in list(ids)? {
                    let notification = (|| {
                        optional_plain(
                            d(s)?,
                            c"notify",
                            &[
                                id,
                                fields(
                                    s,
                                    &[
                                        ("operationId", key),
                                        ("kind", text(s, "applied")?),
                                        ("queued", flag(s, true)?),
                                    ],
                                )?,
                            ],
                        )
                    })();
                    if let Err(error) = notification {
                        let e = caught(s, &error)?;
                        warn(
                            s,
                            "[task-attribution] notification failed",
                            e.get(c"message")?,
                        )?;
                    }
                }
            } else {
                let current = or!(get(s, "task-op", key)?, row)?;
                if current.get(c"status")?.is_string("queued")? {
                    set(
                        s,
                        "task-op",
                        key,
                        patch(
                            current,
                            &[
                                ("status", text(s, "failed")?),
                                ("resolvedAt", time(s)?),
                                (
                                    "lastError",
                                    text(
                                        s,
                                        if length(f.get(c"missing")?)? > 0 {
                                            "turn_not_found"
                                        } else {
                                            "queue_unavailable"
                                        },
                                    )?,
                                ),
                            ],
                        )?,
                    )?;
                    increment(f, c"failed")?;
                }
            }
            undef(s)
        })?;
        let handled = recover(handled, f, |f, a| {
            let s = frame_owner(f)?;
            let e = a[0];
            let code = e.optional(c"code")?;
            if code.is_string("turn_busy")? || code.is_string("task_switching")? {
                increment(f, c"waiting")?;
                return undef(s);
            }
            if code.is_string("operation_cancelled")? {
                return undef(s);
            }
            let row = f.get(c"record")?;
            let current = or!(get(s, "task-op", row.get(c"id")?)?, row)?;
            if !current.get(c"status")?.is_string("queued")? {
                return undef(s);
            }
            set(
                s,
                "task-op",
                row.get(c"id")?,
                patch(
                    current,
                    &[
                        ("status", text(s, "failed")?),
                        ("resolvedAt", time(s)?),
                        ("lastError", string(or!(code, text(s, "failed")?)?)?),
                    ],
                )?,
            )?;
            warn(
                s,
                "[task-attribution] queued change failed",
                or!(code, e.optional(c"message")?)?,
            )?;
            increment(f, c"failed")?;
            undef(s)
        })?;
        return then(handled, f, drain_next);
    }
    f.get(c"result")
}
fn drain<'a>(s: L<'a>, options: L<'a>) -> Result<L<'a>> {
    async_result(s, || {
        let rows = filter(rows(s, "task-op")?, |r| {
            r.get(c"status")?.is_string("queued")
        })?;
        call(
            rows,
            c"sort",
            &[function(s, "", 2, 2, |s, a| {
                num(
                    s,
                    zero(a[0].get(c"queuedAt")?)? - zero(a[1].get(c"queuedAt")?)?,
                )
            })?],
        )?;
        let rows = slice(
            rows,
            0.,
            Some(with_default(options.get(c"limit")?, num(s, 25.)?)?.number()?),
        )?;
        drain_next(
            frame(
                s,
                &[
                    ("rows", rows),
                    ("index", num(s, 0.)?),
                    (
                        "result",
                        fields(
                            s,
                            &[
                                ("applied", num(s, 0.)?),
                                ("expired", num(s, 0.)?),
                                ("failed", num(s, 0.)?),
                                ("waiting", num(s, 0.)?),
                            ],
                        )?,
                    ),
                ],
            )?,
            &mut [],
        )
    })
}
pub(super) fn create<'a>(p: L<'a>, deps: L<'a>) -> Result<L<'a>> {
    let deps = capture(
        deps,
        &[
            c"store",
            c"revisionOf",
            c"isTurnBusy",
            c"readCurrentTurn",
            c"resolveTarget",
            c"taskTitle",
            c"effectiveTaskOf",
            c"turnOrderOf",
            c"scopeOf",
            c"notify",
            c"now",
        ],
    )?;
    let s = state(p, deps)?;
    s.set(
        c"now",
        with_default(
            deps.get(c"now")?,
            function(p, "now", 0, 0, |p, _| clock(p))?,
        )?,
    )?;
    let api = defaulted_methods(
        s,
        &[
            ("preview", 1, 1, |s, a| preview(s, a[0])),
            ("apply", 1, 1, |s, a| apply(s, a[0])),
            ("get", 1, 1, |s, a| public(by_id(s, a[0])?)),
            ("undo", 1, 1, |s, a| undo(s, a[0])),
            ("cancel", 1, 1, |s, a| {
                let input = a[0];
                let row = by_id(s, input.get(c"operationId")?)?;
                if row.get(c"status")?.is_string("cancelled")? {
                    return public(row);
                }
                if !row.get(c"status")?.is_string("queued")? {
                    return Err(failure(
                        s,
                        "operation_not_queued",
                        "Only a queued change can be cancelled",
                        409.,
                    )?);
                }
                let client = input.get(c"clientMsgId")?;
                if !client.nullish()? && !valid_id(string(client)?)? {
                    return Err(failure(s, "invalid_input", "invalid clientMsgId", 400.)?);
                }
                let next = patch(
                    row,
                    &[
                        ("status", text(s, "cancelled")?),
                        ("resolvedAt", time(s)?),
                        ("cancelClientMsgId", or!(client, null(s)?)?),
                    ],
                )?;
                set(
                    s,
                    "task-op",
                    op_key(s, row.get(c"shellId")?, row.get(c"clientMsgId")?)?,
                    next,
                )?;
                public(next)
            }),
            ("drain", 0, 1, |s, a| drain(s, default_object(a[0])?)),
            ("start", 0, 1, |s, a| {
                let first = recover(drain(s, fields(s, &[])?)?, s, |s, _| undef(s))?;
                if !s.get(c"timer")?.truthy()? {
                    let n = zero(with_default(a[0], num(s, 5000.)?)?)?;
                    start_timer(
                        s,
                        num(s, if n == 0. { 5000. } else { n }.max(1000.))?,
                        |s, _| {
                            ignored(s, || drain(s, fields(s, &[])?))?;
                            undef(s)
                        },
                    )?;
                }
                Ok(first)
            }),
            ("stop", 0, 0, |s, _| stop_timer(s)),
            ("list", 1, 1, |s, a| {
                map(
                    filter(rows(s, "task-op")?, |r| {
                        Ok(!a[0].truthy()? || r.get(c"shellId")?.equals(a[0])?)
                    })?,
                    public,
                )
            }),
            ("purgeShell", 1, 1, |s, a| {
                let records = filter(rows(s, "task-op")?, |r| r.get(c"shellId")?.equals(a[0]))?;
                transaction(s, frame(s, &[("records", records)])?, |f, _| {
                    let s = frame_owner(f)?;
                    let mut overlays = 0.;
                    let records = f.get(c"records")?;
                    for r in list(records)? {
                        remove(
                            s,
                            "task-op",
                            op_key(s, r.get(c"shellId")?, r.get(c"clientMsgId")?)?,
                        )?;
                        for old in list(empty_or(r.get(c"previous")?)?)? {
                            let key = key_pair(old.get(c"sessionId")?, old.get(c"turnId")?)?;
                            if get(s, "turn-attr", key)?
                                .optional(c"operationId")?
                                .equals(r.get(c"id")?)?
                            {
                                remove(s, "turn-attr", key)?;
                                overlays += 1.;
                            }
                        }
                    }
                    fields(
                        s,
                        &[
                            ("operations", records.get(c"length")?),
                            ("overlays", num(s, overlays)?),
                        ],
                    )
                })
            }),
            ("expireOlderThan", 1, 1, |s, a| {
                let limit = if a[0].truthy()? {
                    a[0].number()?
                } else {
                    time(s)?.number()? - 2592000000.
                };
                let mut removed = 0.;
                for r in list(rows(s, "task-op")?)? {
                    let status = fold_string(r.get(c"status")?)?;
                    if !["reverted", "cancelled", "queued_expired", "failed"]
                        .contains(&status.as_str())
                    {
                        continue;
                    }
                    let at = if status == "reverted" {
                        r.get(c"undoneAt")?
                    } else {
                        or!(r.get(c"resolvedAt")?, r.get(c"queuedAt")?)?
                    };
                    if at.truthy()? && at.number()? < limit {
                        remove(
                            s,
                            "task-op",
                            op_key(s, r.get(c"shellId")?, r.get(c"clientMsgId")?)?,
                        )?;
                        removed += 1.;
                    }
                }
                num(s, removed)
            }),
        ],
    )?;
    api.set(c"overlay", overlay(s)?)?;
    Ok(api)
}
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    fields(
        p,
        &[
            (
                "createTaskOperations",
                function(p, "createTaskOperations", 1, 1, |p, a| create(p, a[0]))?,
            ),
            (
                "createAttributionOverlay",
                function(p, "createAttributionOverlay", 1, 1, |p, a| {
                    overlay(state(p, fields(p, &[("store", a[0])])?)?)
                })?,
            ),
            ("MAX_TURNS_PER_OPERATION", num(p, 50.)?),
            ("MAX_RANGE_TURNS", num(p, 500.)?),
        ],
    )
}

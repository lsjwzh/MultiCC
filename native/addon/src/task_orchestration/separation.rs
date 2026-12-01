use super::*;
fn source<'a>(s: L<'a>, sid: L<'a>, rid: L<'a>) -> Result<L<'a>> {
    let receipt = get(s, "receipt", rid)?;
    let task = if receipt.truthy()? {
        get(s, "task", receipt.get(c"taskId")?)?
    } else {
        null(s)?
    };
    if !task.truthy()? || !task.get(c"sessionId")?.equals(sid)? {
        return Err(failure(
            s,
            "separation_not_found",
            "Separation suggestion not found",
            404.,
        )?);
    }
    fields(
        s,
        &[
            ("receipt", receipt),
            ("source", task),
            ("shell", get(s, "shell", receipt.get(c"shellId")?)?),
        ],
    )
}
fn usable_shell<'a>(s: L<'a>, suggestion: L<'a>, source: L<'a>, shell: L<'a>) -> Result<bool> {
    Ok(!opt(s, c"isDeletedTask", &[source.get(c"id")?])?.truthy()?
        && !opt(s, c"getTask", &[source.get(c"id")?])?
            .optional(c"status")?
            .is_string("archived")?
        && shell
            .optional(c"currentTaskId")?
            .equals(source.get(c"id")?)?
        && shell
            .optional(c"cursorReceiptId")?
            .equals(suggestion.get(c"receiptId")?)?
        && shell
            .optional(c"cursorVersion")?
            .equals(suggestion.get(c"cursorVersion")?)?)
}
fn current<'a>(s: L<'a>, suggestion: L<'a>, anchored: bool) -> Result<bool> {
    let state = source(
        s,
        suggestion.get(c"sessionId")?,
        suggestion.get(c"receiptId")?,
    )?;
    let task = state.get(c"source")?;
    if !usable_shell(s, suggestion, task, state.get(c"shell")?)? {
        return Ok(false);
    }
    let history = dep(s, c"getHistory", &[task.get(c"sessionId")?])?;
    if anchored {
        return find(history, |m| {
            m.get(c"id")?.equals(suggestion.get(c"anchorMessageId")?)
        })?
        .truthy();
    }
    for m in list(history)?.iter().rev() {
        if (m.get(c"role")?.is_string("user")? || m.get(c"role")?.is_string("assistant")?)
            && m.get(c"content")?.truthy()?
        {
            return m.get(c"id")?.equals(suggestion.get(c"anchorMessageId")?);
        }
    }
    Ok(false)
}
fn split_alive<'a>(s: L<'a>, suggestion: L<'a>) -> Result<bool> {
    let src = source(
        s,
        suggestion.get(c"sessionId")?,
        suggestion.get(c"receiptId")?,
    )?
    .get(c"source")?;
    if opt(s, c"isDeletedTask", &[src.get(c"id")?])?.truthy()?
        || opt(s, c"getTask", &[src.get(c"id")?])?
            .optional(c"status")?
            .is_string("archived")?
    {
        return Ok(false);
    }
    let target = if suggestion.get(c"taskId")?.truthy()? {
        get(s, "task", suggestion.get(c"taskId")?)?
    } else {
        null(s)?
    };
    if !target.truthy()?
        || opt(s, c"isDeletedTask", &[target.get(c"id")?])?.truthy()?
        || opt(s, c"getTask", &[target.get(c"id")?])?
            .optional(c"status")?
            .is_string("archived")?
    {
        return Ok(false);
    }
    find(dep(s, c"getHistory", &[src.get(c"sessionId")?])?, |m| {
        Ok(m.get(c"id")?.equals(suggestion.get(c"anchorMessageId")?)?
            || (suggestion.get(c"taskId")?.truthy()?
                && m.get(c"taskId")?.equals(suggestion.get(c"taskId")?)?))
    })?
    .truthy()
}
fn usable<'a>(s: L<'a>, suggestion: L<'a>) -> Result<bool> {
    Ok(current(s, suggestion, false)?
        || (suggestion.get(c"phase")?.is_string("blocked")? && current(s, suggestion, true)?))
}
fn public<'a>(s: L<'a>, suggestion: L<'a>) -> Result<L<'a>> {
    if !suggestion.get(c"taskId")?.truthy()? {
        let valid = current(s, suggestion, false)?;
        if !valid
            && suggestion.get(c"phase")?.is_string("blocked")?
            && current(s, suggestion, true)?
        {
            return patch(
                suggestion,
                &[("deferred", flag(s, true)?), ("stale", flag(s, false)?)],
            );
        }
        if !valid {
            return if suggestion.get(c"deferredAt")?.truthy()? {
                patch(
                    suggestion,
                    &[("deferred", flag(s, true)?), ("stale", flag(s, true)?)],
                )
            } else {
                null(s)
            };
        }
        return if suggestion.get(c"deferredAt")?.truthy()? {
            patch(
                suggestion,
                &[("deferred", flag(s, true)?), ("stale", flag(s, false)?)],
            )
        } else {
            Ok(suggestion)
        };
    }
    let parked = suggestion.get(c"deferredAt")?.truthy()?
        || suggestion.get(c"phase")?.is_string("blocked")?;
    let alive = split_alive(s, suggestion)?;
    if !alive && !parked {
        return null(s);
    }
    if parked {
        patch(
            suggestion,
            &[("deferred", flag(s, true)?), ("stale", flag(s, !alive)?)],
        )
    } else {
        Ok(suggestion)
    }
}
fn changed<'a>(s: L<'a>, sid: L<'a>) -> Result<()> {
    if let Err(error) = opt(s, c"onSeparationChanged", &[sid]) {
        let e = caught(s, &error)?;
        warn(
            s,
            "[task-separation] notification failed",
            e.get(c"message")?,
        )?;
    }
    Ok(())
}
fn capacity<'a>(s: L<'a>, dir: L<'a>) -> Result<bool> {
    call(
        b(s, c"taskShellCapacity")?,
        c"directoryAtCapacity",
        &[s.get(c"store")?, dir],
    )?
    .truthy()
}
fn runtime<'a>(s: L<'a>, source: L<'a>, record: L<'a>) -> Result<L<'a>> {
    let out = spread(source.get(c"runtime")?)?;
    for k in [
        c"cli",
        c"model",
        c"provider",
        c"providerSelection",
        c"effort",
        c"claudeWorkflow",
        c"preferSubtasks",
        c"agent",
        c"subagent",
    ] {
        let v = record.optional(k)?;
        if !v.undefined()? {
            out.set(k, v)?;
        }
    }
    let _ = s;
    Ok(out)
}
fn propose_write<'a>(f: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let s = frame_owner(f)?;
    let suggestion = f.get(c"suggestion")?;
    if !current(s, suggestion, false)? {
        return null(s);
    }
    transaction(s, f, |f, _| {
        let s = frame_owner(f)?;
        let suggestion = f.get(c"suggestion")?;
        let src = f.get(c"source")?;
        let shell = f.get(c"shell")?;
        let id = f.get(c"taskId")?;
        if !get(s, "task", id)?.truthy()? && capacity(s, src.get(c"dirId")?)? {
            return Err(fail(s, "task_shell_task_limit")?);
        }
        if !get(s, "task", id)?.truthy()? {
            set(
                s,
                "task",
                id,
                fields(
                    s,
                    &[
                        ("id", id),
                        ("dirId", src.get(c"dirId")?),
                        (
                            "sessionId",
                            call(text(s, "task-")?, c"concat", &[slice(id, 4., None)?])?,
                        ),
                        ("ownerShellId", or!(shell.optional(c"id")?, null(s)?)?),
                        ("title", suggestion.get(c"title")?),
                        ("taskFirst", flag(s, true)?),
                        ("separatedFromTaskId", src.get(c"id")?),
                        ("embedded", flag(s, true)?),
                        ("ready", flag(s, false)?),
                        ("snapshotIds", array(s)?),
                        ("createdAt", clock(s)?),
                        ("runtime", runtime(s, src, f.get(c"record")?)?),
                    ],
                )?,
            )?;
        }
        if shell.truthy()? {
            set(
                s,
                "link",
                key_pair(shell.get(c"id")?, id)?,
                fields(s, &[("shellId", shell.get(c"id")?), ("taskId", id)])?,
            )?;
        }
        optional(d(s)?.get(c"roles")?, c"inherit", &[src.get(c"id")?, id])?;
        suggestion.set(c"taskId", id)?;
        set(s, "task-separation", suggestion.get(c"id")?, suggestion)?;
        undef(s)
    })?;
    let task = get(s, "task", f.get(c"taskId")?)?;
    let indexed = then(
        resolved(undef(s)?)?,
        frame(s, &[("task", task)])?,
        |f, _| dep(frame_owner(f)?, c"indexTask", &[f.get(c"task")?]),
    )?;
    let indexed = then(indexed, s, |s, a| {
        if !a[0].optional(c"ok")?.truthy()? {
            call(
                s.global()?.get(c"console")?,
                c"warn",
                &[text(s, "[task-separation] embedded task index failed")?],
            )?;
        }
        undef(s)
    })?;
    recover(indexed, s, |s, a| {
        warn(
            s,
            "[task-separation] embedded task index failed",
            a[0].get(c"message")?,
        )?;
        undef(s)
    })?;
    changed(s, suggestion.get(c"sessionId")?)?;
    Ok(suggestion)
}
fn propose<'a>(s: L<'a>, sid: L<'a>, rid: L<'a>, input: L<'a>) -> Result<L<'a>> {
    async_result(s, || {
        if !input.get(c"separation")?.optional(c"title")?.truthy()?
            || !input.get(c"turnId")?.truthy()?
            || !input.get(c"anchorMessageId")?.truthy()?
        {
            return null(s);
        }
        let state = source(s, sid, rid)?;
        let receipt = state.get(c"receipt")?;
        let src = state.get(c"source")?;
        let shell = state.get(c"shell")?;
        let history = dep(s, c"getHistory", &[sid])?;
        let mut start = None;
        for (i, m) in list(history)?.iter().enumerate() {
            if m.get(c"role")?.is_string("user")?
                && (m.get(c"clientMsgId")?.equals(receipt.get(c"id")?)?
                    || m.get(c"turnId")?.equals(input.get(c"turnId")?)?)
            {
                start = Some(i);
                break;
            }
        }
        let Some(start) = start.filter(|i| *i > 0) else {
            return null(s);
        };
        if !find(slice(history, 0., Some(start as f64))?, |m| {
            Ok(m.get(c"role")?.is_string("user")?
                && !m.get(c"displayOnly")?.truthy()?
                && m.get(c"content")?.truthy()?)
        })?
        .truthy()?
        {
            return null(s);
        }
        let id = id_hash(s, "sep_", arr(s, &[sid, rid, input.get(c"turnId")?])?, 32.)?;
        let old = get(s, "task-separation", id)?;
        if old.truthy()? {
            return Ok(old);
        }
        let title = slice(
            call(
                string(input.get(c"separation")?.get(c"title")?)?,
                c"trim",
                &[],
            )?,
            0.,
            Some(120.),
        )?;
        let twin = find(rows(s, "task-separation")?, |r| {
            Ok(r.get(c"sourceTaskId")?.equals(src.get(c"id")?)?
                && r.get(c"title")?.equals(title)?
                && (r.get(c"state")?.is_string("pending")?
                    || r.get(c"state")?.is_string("kept")?))
        })?;
        if twin.truthy()? {
            return Ok(twin);
        }
        let suggestion = fields(
            s,
            &[
                ("id", id),
                ("sessionId", sid),
                ("receiptId", rid),
                ("sourceTaskId", src.get(c"id")?),
                ("sourceTitle", src.get(c"title")?),
                ("title", title),
                (
                    "reason",
                    slice(
                        string(or!(
                            input.get(c"separation")?.get(c"reason")?,
                            text(s, "")?
                        )?)?,
                        0.,
                        Some(240.),
                    )?,
                ),
                ("turnId", input.get(c"turnId")?),
                ("anchorMessageId", input.get(c"anchorMessageId")?),
                ("cursorVersion", shell.optional(c"cursorVersion")?),
                ("state", text(s, "pending")?),
                ("createdAt", clock(s)?),
            ],
        )?;
        if !current(s, suggestion, false)? {
            return null(s);
        }
        let task_id = id_hash(s, "tsk_", id, 32.)?;
        let f = frame(
            s,
            &[
                ("suggestion", suggestion),
                ("source", src),
                ("shell", shell),
                ("taskId", task_id),
                ("record", dep(s, c"getRecord", &[sid])?),
            ],
        )?;
        if !get(s, "task", task_id)?.truthy()? && capacity(s, src.get(c"dirId")?)? {
            then(
                port(
                    s,
                    c"ensureTaskSlot",
                    &[src.get(c"dirId")?, arr(s, &[src.get(c"id")?])?],
                )?,
                f,
                propose_write,
            )
        } else {
            propose_write(f, &mut [])
        }
    })
}
fn selection<'a>(s: L<'a>, history: L<'a>, suggestion: L<'a>, receipt: L<'a>) -> Result<L<'a>> {
    let mut end = None;
    for (i, m) in list(history)?.iter().enumerate() {
        if m.get(c"id")?.equals(suggestion.get(c"anchorMessageId")?)? {
            end = Some(i);
            break;
        }
    }
    let candidates = if let Some(end) = end {
        slice(history, 0., Some(end as f64 + 1.))?
    } else {
        history
    };
    let mut selected = filter(candidates, |m| {
        if suggestion.get(c"turnId")?.truthy()? {
            m.get(c"turnId")?.equals(suggestion.get(c"turnId")?)
        } else {
            m.get(c"clientMsgId")?.equals(receipt.get(c"id")?)
        }
    })?;
    if length(selected)? == 0 {
        if let Some(end) = end {
            if !history.element(end as u32)?.get(c"turnId")?.truthy()? {
                let mut start = 0;
                for (i, m) in list(candidates)?.iter().enumerate() {
                    if m.get(c"role")?.is_string("user")? {
                        start = i;
                    }
                }
                selected = slice(candidates, start as f64, None)?;
            }
        }
    }
    if suggestion.get(c"taskId")?.truthy()? {
        let seen = map(selected, |m| m.get(c"id"))?;
        for m in list(filter(history, |m| {
            m.get(c"taskId")?.equals(suggestion.get(c"taskId")?)
        })?)? {
            if !has(seen, m.get(c"id")?)? {
                push(seen, m.get(c"id")?)?;
                push(selected, m)?;
            }
        }
        let ids = map(history, |m| m.get(c"id"))?;
        call(
            selected,
            c"sort",
            &[function(ids, "", 2, 2, |ids, a| {
                num(
                    ids,
                    call(ids, c"indexOf", &[a[0].get(c"id")?])?.number()?
                        - call(ids, c"indexOf", &[a[1].get(c"id")?])?.number()?,
                )
            })?],
        )?;
    }
    let _ = s;
    filter(selected, |m| {
        Ok(
            (m.get(c"role")?.is_string("user")? || m.get(c"role")?.is_string("assistant")?)
                && m.get(c"content")?.truthy()?
                && !m.get(c"displayOnly")?.truthy()?,
        )
    })
}
fn seed_next<'a>(f: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let s = frame_owner(f)?;
    let selected = f.get(c"selected")?;
    let mut i = f.get(c"index")?.number()? as u32;
    while (i as usize) < length(selected)? {
        let m = selected.element(i)?;
        i += 1;
        f.set(c"index", num(f, i as f64)?)?;
        f.set(c"message", m)?;
        let sid = f.get(c"sessionId")?;
        let suggestion = f.get(c"suggestion")?;
        let landed = find(f.get(c"targetHistory")?, |v| {
            Ok(v.get(c"sourceSessionId")?.equals(sid)?
                && v.get(c"sourceMessageId")?.equals(m.get(c"id")?)?)
        })?
        .truthy()?;
        if landed {
            push(f.get(c"landed")?, m.get(c"id")?)?;
            continue;
        }
        let next = patch(
            m,
            &[
                ("taskId", f.get(c"task")?.get(c"id")?),
                ("sourceSessionId", sid),
                ("sourceMessageId", m.get(c"id")?),
                (
                    "contextMessageId",
                    or!(m.get(c"contextMessageId")?, key_pair(sid, m.get(c"id")?)?)?,
                ),
                ("importedBy", suggestion.get(c"id")?),
                ("importedAt", clock(s)?),
            ],
        )?;
        return then(
            port(
                s,
                c"appendHistory",
                &[f.get(c"task")?.get(c"sessionId")?, next],
            )?,
            f,
            |f, a| {
                if !a[0].is_false()? {
                    f.set(c"seeded", num(f, f.get(c"seeded")?.number()? + 1.)?)?;
                    push(f.get(c"landed")?, f.get(c"message")?.get(c"id")?)?;
                }
                seed_next(f, &mut [])
            },
        );
    }
    if length(f.get(c"landed")?)? > 0 && callable(d(s)?.get(c"ports")?.get(c"hideHistory")?)? {
        return recover(
            async_result(s, || {
                port(
                    s,
                    c"hideHistory",
                    &[f.get(c"sessionId")?, f.get(c"landed")?],
                )
            })?,
            s,
            |s, a| {
                warn(
                    s,
                    "[task-separation] source hide failed",
                    a[0].get(c"message")?,
                )?;
                undef(s)
            },
        );
    }
    undef(s)
}
fn visible<'a>(s: L<'a>, sid: L<'a>, suggestion: L<'a>, task: L<'a>) -> Result<L<'a>> {
    let f = frame(
        s,
        &[
            ("sessionId", sid),
            ("suggestion", suggestion),
            ("task", task),
            ("seeded", num(s, 0.)?),
            ("moved", null(s)?),
        ],
    )?;
    let seed = async_result(s, || {
        if !callable(d(s)?.get(c"ports")?.get(c"appendHistory")?)? {
            return undef(s);
        }
        f.set(
            c"targetHistory",
            dep(s, c"getHistory", &[task.get(c"sessionId")?])?,
        )?;
        f.set(
            c"selected",
            selection(
                s,
                dep(s, c"getHistory", &[sid])?,
                suggestion,
                get(s, "receipt", suggestion.get(c"receiptId")?)?,
            )?,
        )?;
        f.set(c"landed", array(s)?)?;
        f.set(c"index", num(s, 0.)?)?;
        seed_next(f, &mut [])
    })?;
    let seed = recover(seed, s, |s, a| {
        warn(
            s,
            "[task-separation] transcript seed failed",
            a[0].get(c"message")?,
        )?;
        undef(s)
    })?;
    then(seed, f, |f, _| {
        let s = frame_owner(f)?;
        let task = f.get(c"task")?;
        let suggestion = f.get(c"suggestion")?;
        let moved = async_result(s, || {
            let value = if callable(d(s)?.get(c"ports")?.get(c"movePendingUserInput")?)? {
                port(
                    s,
                    c"movePendingUserInput",
                    &[
                        f.get(c"sessionId")?,
                        task.get(c"sessionId")?,
                        fields(
                            s,
                            &[
                                ("turnId", suggestion.get(c"turnId")?),
                                ("taskId", task.get(c"id")?),
                            ],
                        )?,
                    ],
                )?
            } else {
                null(s)?
            };
            then(value, f, |f, a| {
                if a[0].optional(c"ok")?.truthy()? {
                    f.set(c"moved", or!(a[0].get(c"requestId")?, flag(f, true)?)?)?;
                }
                undef(f)
            })
        })?;
        let moved = recover(moved, s, |s, a| {
            warn(
                s,
                "[task-separation] pending input move failed",
                a[0].get(c"message")?,
            )?;
            undef(s)
        })?;
        then(moved, f, |f, _| {
            fields(
                f,
                &[
                    ("seededMessages", f.get(c"seeded")?),
                    ("movedUserInput", f.get(c"moved")?),
                ],
            )
        })
    })
}
fn tail<'a>(s: L<'a>, sid: L<'a>) -> Result<L<'a>> {
    or!(
        call(dep(s, c"getHistory", &[sid])?, c"at", &[num(s, -1.)?])?.optional(c"id")?,
        null(s)?,
    )
}
fn alive(f: L<'_>) -> Result<bool> {
    let s = frame_owner(f)?;
    let suggestion = f.get(c"suggestion")?;
    if f.get(c"legacy")?.truthy()? {
        usable(s, suggestion)
    } else {
        split_alive(s, suggestion)
    }
}
fn barrier_write<'a>(f: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let s = frame_owner(f)?;
    let barrier = a[0].get(c"barrier")?;
    let code = a[0].get(c"code")?;
    let sid = f.get(c"sessionId")?;
    let suggestion = f.get(c"suggestion")?;
    f.set(c"barrier", barrier)?;
    f.set(c"code", code)?;
    if !alive(f)? || !tail(s, sid)?.equals(f.get(c"tail")?)? {
        return Err(fail(s, "separation_stale")?);
    }
    let snapshot = call(
        b(s, c"taskShellPorts")?.get(c"historyContext")?,
        c"handoffSnapshot",
        &[
            f.get(c"targetTaskId")?,
            dep(s, c"getHistory", &[sid])?,
            patch(
                suggestion,
                &[
                    ("receipt", f.get(c"receipt")?),
                    (
                        "sourceWorkspace",
                        dep(s, c"getRecord", &[sid])?.optional(c"worktreePath")?,
                    ),
                ],
            )?,
        ],
    )?;
    if !snapshot.truthy()? {
        return Err(fail(s, "separation_context_missing")?);
    }
    f.set(c"snapshot", snapshot)?;
    f.set(c"record", dep(s, c"getRecord", &[sid])?)?;
    transaction(s, f, |f, _| {
        let s = frame_owner(f)?;
        let src = f.get(c"source")?;
        let sid = f.get(c"sessionId")?;
        let legacy = f.get(c"legacy")?.truthy()?;
        let code = f.get(c"code")?;
        let record = f.get(c"record")?;
        if !alive(f)? || !tail(s, sid)?.equals(f.get(c"tail")?)? {
            return Err(fail(s, "separation_stale")?);
        }
        if legacy && capacity(s, src.get(c"dirId")?)? {
            return Err(fail(s, "task_shell_task_limit")?);
        }
        let snapshot = f.get(c"snapshot")?;
        set(s, "snapshot", snapshot.get(c"hash")?, snapshot)?;
        let baseline = fields(
            s,
            &[
                ("commit", code.get(c"head")?),
                ("branch", or!(record.optional(c"branch")?, null(s)?)?),
                ("sourceSessionId", sid),
                (
                    "sourceWorkspace",
                    or!(record.optional(c"worktreePath")?, null(s)?)?,
                ),
            ],
        )?;
        let task = if legacy {
            let task = fields(
                s,
                &[
                    ("id", f.get(c"targetTaskId")?),
                    ("dirId", src.get(c"dirId")?),
                    ("sessionId", f.get(c"targetSessionId")?),
                    ("ownerShellId", f.get(c"shellId")?),
                    ("title", f.get(c"suggestion")?.get(c"title")?),
                    ("taskFirst", flag(s, true)?),
                    ("separatedFromTaskId", src.get(c"id")?),
                    ("ready", flag(s, false)?),
                    ("snapshotIds", arr(s, &[snapshot.get(c"hash")?])?),
                    ("forkBaseline", baseline),
                    ("createdAt", clock(s)?),
                    ("runtime", runtime(s, src, record)?),
                ],
            )?;
            set(s, "task", task.get(c"id")?, task)?;
            optional(
                d(s)?.get(c"roles")?,
                c"inherit",
                &[src.get(c"id")?, task.get(c"id")?],
            )?;
            task
        } else {
            let task = f.get(c"task")?;
            let old_shell = task.get(c"ownerShellId")?;
            let next = patch(
                task,
                &[
                    ("ownerShellId", f.get(c"shellId")?),
                    ("embedded", flag(s, false)?),
                    (
                        "snapshotIds",
                        unique(call(
                            empty_or(task.get(c"snapshotIds")?)?,
                            c"concat",
                            &[arr(s, &[snapshot.get(c"hash")?])?],
                        )?)?,
                    ),
                    ("forkBaseline", or!(task.get(c"forkBaseline")?, baseline)?),
                ],
            )?;
            set(s, "task", next.get(c"id")?, next)?;
            if old_shell.truthy()? && !old_shell.equals(f.get(c"shellId")?)? {
                remove(s, "link", key_pair(old_shell, next.get(c"id")?)?)?;
            }
            next
        };
        f.set(c"task", task)?;
        let shell = f.get(c"shellId")?;
        if !get(s, "shell", shell)?.truthy()? {
            set(
                s,
                "shell",
                shell,
                fields(
                    s,
                    &[
                        ("id", shell),
                        ("sourceSessionId", f.get(c"targetSessionId")?),
                        ("dirId", task.get(c"dirId")?),
                        ("standalone", flag(s, true)?),
                        ("currentTaskId", task.get(c"id")?),
                        ("defaultTaskId", task.get(c"id")?),
                        ("cursorVersion", num(s, 0.)?),
                        ("createdAt", or!(task.get(c"createdAt")?, clock(s)?)?),
                    ],
                )?,
            )?;
        }
        set(
            s,
            "link",
            key_pair(shell, task.get(c"id")?)?,
            fields(s, &[("shellId", shell), ("taskId", task.get(c"id")?)])?,
        )?;
        let suggestion = patch(
            f.get(c"suggestion")?,
            &[
                ("taskId", task.get(c"id")?),
                ("barrierId", f.get(c"barrier")?.get(c"id")?),
                ("deliveryKind", text(s, "workspace_snapshot")?),
                ("integrationId", null(s)?),
                ("phase", text(s, "target_recorded")?),
                ("lastError", null(s)?),
            ],
        )?;
        f.set(c"suggestion", suggestion)?;
        set(s, "task-separation", suggestion.get(c"id")?, suggestion)?;
        undef(s)
    })?;
    let task = f.get(c"task")?;
    if !task.get(c"ready")?.truthy()? {
        set(
            s,
            "task-separation",
            suggestion.get(c"id")?,
            patch(
                f.get(c"suggestion")?,
                &[
                    ("phase", text(s, "creating_execution")?),
                    ("lastError", null(s)?),
                ],
            )?,
        )?;
        then(
            dep(s, c"createExecution", &[task, task.get(c"runtime")?])?,
            f,
            |f, a| {
                let s = frame_owner(f)?;
                let created = a[0];
                if !created.optional(c"ok")?.truthy()? {
                    return Err(failure(
                        s,
                        &fold_string(or!(
                            created.optional(c"code")?,
                            text(s, "execution_create_failed")?,
                        )?)?,
                        &fold_string(or!(
                            created.optional(c"error")?,
                            text(s, "Execution creation failed")?,
                        )?)?,
                        409.,
                    )?);
                }
                let task = patch(
                    f.get(c"task")?,
                    &[
                        ("ready", flag(s, true)?),
                        ("baseline", created.get(c"baseline")?),
                    ],
                )?;
                f.set(c"task", task)?;
                set(s, "task", task.get(c"id")?, task)?;
                transfer(f)
            },
        )
    } else {
        transfer(f)
    }
}
fn transfer(f: L<'_>) -> Result<L<'_>> {
    let s = frame_owner(f)?;
    let suggestion = f.get(c"suggestion")?;
    let task = f.get(c"task")?;
    if !callable(d(s)?.get(c"ports")?.get(c"transferWorkspace")?)? {
        return Err(fail(s, "separation_transfer_unavailable")?);
    }
    set(
        s,
        "task-separation",
        suggestion.get(c"id")?,
        patch(
            suggestion,
            &[
                ("phase", text(s, "transferring_workspace")?),
                ("lastError", null(s)?),
            ],
        )?,
    )?;
    let input = fields(
        s,
        &[
            ("separationId", suggestion.get(c"id")?),
            ("turnId", suggestion.get(c"turnId")?),
            ("barrierId", f.get(c"barrier")?.get(c"id")?),
            ("sourceSessionId", f.get(c"sessionId")?),
            ("sourceTaskId", f.get(c"source")?.get(c"id")?),
            ("targetTaskId", task.get(c"id")?),
            ("targetSessionId", task.get(c"sessionId")?),
            (
                "baseCommit",
                or!(
                    task.get(c"forkBaseline")?.optional(c"commit")?,
                    f.get(c"code")?.get(c"head")?,
                )?,
            ),
        ],
    )?;
    then(port(s, c"transferWorkspace", &[input])?, f, |f, a| {
        let s = frame_owner(f)?;
        let moved = a[0];
        if !moved.optional(c"ok")?.truthy()? {
            return Err(failure(
                s,
                &fold_string(or!(
                    moved.optional(c"code")?,
                    text(s, "workspace_transfer_failed")?,
                )?)?,
                &fold_string(or!(
                    moved.optional(c"error")?,
                    text(s, "The source checkout could not be moved to the new task")?,
                )?)?,
                409.,
            )?);
        }
        let task = f.get(c"task")?;
        let baseline = spread(or!(task.get(c"baseline")?, fields(s, &[])?)?)?;
        if moved.get(c"worktreePath")?.truthy()? {
            baseline.set(c"worktreePath", moved.get(c"worktreePath")?)?;
            baseline.set(c"branch", or!(moved.get(c"branch")?, null(s)?)?)?;
        }
        let task = patch(task, &[("baseline", baseline)])?;
        f.set(c"task", task)?;
        set(s, "task", task.get(c"id")?, task)?;
        undef(s)
    })
}
fn after_barrier<'a>(f: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let s = frame_owner(f)?;
    let suggestion = f.get(c"suggestion")?;
    let task = f.get(c"task")?;
    set(
        s,
        "task-separation",
        suggestion.get(c"id")?,
        patch(
            suggestion,
            &[
                ("phase", text(s, "indexing_task")?),
                ("lastError", null(s)?),
            ],
        )?,
    )?;
    then(dep(s, c"indexTask", &[task])?, f, |f, a| {
        let s = frame_owner(f)?;
        let task = f.get(c"task")?;
        let suggestion = f.get(c"suggestion")?;
        if !a[0].optional(c"ok")?.truthy()? {
            return Err(fail(s, "task_index_failed")?);
        }
        let application = port(
            s,
            c"recordSeparationApplication",
            &[fields(
                s,
                &[
                    ("separationId", suggestion.get(c"id")?),
                    ("sourceSessionId", f.get(c"sessionId")?),
                    ("sourceTaskId", f.get(c"source")?.get(c"id")?),
                    ("targetTaskId", task.get(c"id")?),
                    ("targetSessionId", task.get(c"sessionId")?),
                    ("targetShellId", task.get(c"ownerShellId")?),
                    ("turnId", suggestion.get(c"turnId")?),
                    ("barrierId", suggestion.get(c"barrierId")?),
                ],
            )?],
        )?;
        f.set(c"application", application)?;
        then(
            visible(s, f.get(c"sessionId")?, suggestion, task)?,
            f,
            |f, a| {
                let s = frame_owner(f)?;
                let task = f.get(c"task")?;
                let suggestion = f.get(c"suggestion")?;
                let encode = s.global()?.get(c"encodeURIComponent")?;
                let url = call(
                    text(s, "/air?dir=")?,
                    c"concat",
                    &[
                        encode.call_plain(&[task.get(c"dirId")?])?,
                        text(s, "&task=")?,
                        encode.call_plain(&[task.get(c"id")?])?,
                    ],
                )?;
                let result = fields(
                    s,
                    &[
                        ("ok", flag(s, true)?),
                        ("decision", f.get(c"decision")?),
                        ("taskId", task.get(c"id")?),
                        ("sessionId", task.get(c"sessionId")?),
                        ("seededMessages", a[0].get(c"seededMessages")?),
                        ("movedUserInput", a[0].get(c"movedUserInput")?),
                        ("url", url),
                    ],
                )?;
                set(
                    s,
                    "task-separation",
                    suggestion.get(c"id")?,
                    patch(
                        suggestion,
                        &[
                            ("state", text(s, "separated")?),
                            ("phase", text(s, "applied")?),
                            ("applicationId", f.get(c"application")?.get(c"id")?),
                            ("resolvedAt", clock(s)?),
                            ("lastError", null(s)?),
                            ("result", result),
                        ],
                    )?,
                )?;
                changed(s, f.get(c"sessionId")?)?;
                Ok(result)
            },
        )
    })
}
fn run_barrier<'a>(f: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let s = frame_owner(f)?;
    let suggestion = f.get(c"suggestion")?;
    let input = fields(
        s,
        &[
            ("sessionId", f.get(c"sessionId")?),
            ("turnId", suggestion.get(c"turnId")?),
            ("separationId", suggestion.get(c"id")?),
        ],
    )?;
    then(
        port(
            s,
            c"withSeparationBarrier",
            &[
                input,
                function(f, "separationBarrier", 1, 1, |f, a| {
                    async_result(f, || barrier_write(f, a))
                })?,
            ],
        )?,
        f,
        after_barrier,
    )
}
fn decide<'a>(s: L<'a>, sid: L<'a>, id: L<'a>, decision: L<'a>) -> Result<L<'a>> {
    async_result(s, || {
        if !["separate", "keep", "defer"].contains(&fold_string(decision)?.as_str()) {
            return Err(failure(
                s,
                "invalid_input",
                "decision must be separate, keep or defer",
                400.,
            )?);
        }
        let suggestion = get(s, "task-separation", id)?;
        if !suggestion.truthy()? || !suggestion.get(c"sessionId")?.equals(sid)? {
            return Err(failure(
                s,
                "separation_not_found",
                "Separation suggestion not found",
                404.,
            )?);
        }
        let pending = call(s.get(c"flights")?, c"get", &[id])?;
        let f = frame(
            s,
            &[
                ("sessionId", sid),
                ("id", id),
                ("decision", decision),
                ("suggestion", suggestion),
            ],
        )?;
        if pending.truthy()? {
            return then(pending, f, |f, _| {
                decide(
                    frame_owner(f)?,
                    f.get(c"sessionId")?,
                    f.get(c"id")?,
                    f.get(c"decision")?,
                )
            });
        }
        if decision.is_string("defer")? {
            set(
                s,
                "task-separation",
                id,
                patch(
                    suggestion,
                    &[
                        (
                            "deferredAt",
                            or!(suggestion.get(c"deferredAt")?, clock(s)?)?,
                        ),
                        (
                            "deferCount",
                            num(s, zero(suggestion.get(c"deferCount")?)? + 1.)?,
                        ),
                    ],
                )?,
            )?;
            changed(s, sid)?;
            return fields(
                s,
                &[
                    ("ok", flag(s, true)?),
                    ("decision", decision),
                    ("id", id),
                    ("deferred", flag(s, true)?),
                ],
            );
        }
        if suggestion.get(c"state")?.is_string("separated")? {
            if !decision.is_string("separate")? {
                return Err(fail(s, "separation_already_resolved")?);
            }
            return suggestion.get(c"result");
        }
        if suggestion.get(c"state")?.is_string("kept")? {
            if decision.is_string("keep")? {
                return fields(s, &[("ok", flag(s, true)?), ("decision", decision)]);
            }
            if !suggestion.get(c"taskId")?.truthy()? {
                return Err(fail(s, "separation_already_resolved")?);
            }
        }
        if decision.is_string("keep")? {
            let task = if suggestion.get(c"taskId")?.truthy()? {
                get(s, "task", suggestion.get(c"taskId")?)?
            } else {
                null(s)?
            };
            if task.truthy()? && !task.get(c"embedded")?.is_true()? {
                return Err(failure(
                    s,
                    "separation_already_confirmed",
                    "Separation was already confirmed; retry to finish creating the task",
                    409.,
                )?);
            }
            set(
                s,
                "task-separation",
                id,
                patch(
                    suggestion,
                    &[("state", text(s, "kept")?), ("resolvedAt", clock(s)?)],
                )?,
            )?;
            changed(s, sid)?;
            return fields(s, &[("ok", flag(s, true)?), ("decision", decision)]);
        }
        if !(if suggestion.get(c"taskId")?.truthy()? {
            split_alive(s, suggestion)?
        } else {
            usable(s, suggestion)?
        }) {
            return Err(failure(
                s,
                "separation_stale",
                "The conversation has advanced; this suggestion has expired",
                409.,
            )?);
        }
        let pending = async_result(s, || {
            let state = source(s, sid, suggestion.get(c"receiptId")?)?;
            let src = state.get(c"source")?;
            f.set(c"source", src)?;
            f.set(c"receipt", state.get(c"receipt")?)?;
            if opt(s, c"isTaskLifecycleBusy", &[src.get(c"id")?])?.truthy()? {
                return Err(failure(
                    s,
                    "task_busy",
                    "The source task is changing lifecycle state",
                    409.,
                )?);
            }
            f.set(c"tail", tail(s, sid)?)?;
            let task = if suggestion.get(c"taskId")?.truthy()? {
                get(s, "task", suggestion.get(c"taskId")?)?
            } else {
                null(s)?
            };
            let legacy = !task.truthy()?;
            f.set(c"legacy", flag(s, legacy)?)?;
            f.set(c"task", task)?;
            if !callable(d(s)?.get(c"ports")?.get(c"withSeparationBarrier")?)? {
                return Err(fail(s, "separation_barrier_unavailable")?);
            }
            if !callable(d(s)?.get(c"ports")?.get(c"recordSeparationApplication")?)? {
                return Err(fail(s, "separation_application_unavailable")?);
            }
            let target = if legacy {
                id_hash(s, "tsk_", id, 32.)?
            } else {
                task.get(c"id")?
            };
            let target_session = if legacy {
                call(text(s, "task-")?, c"concat", &[slice(target, 4., None)?])?
            } else {
                task.get(c"sessionId")?
            };
            f.set(c"targetTaskId", target)?;
            f.set(c"targetSessionId", target_session)?;
            f.set(c"shellId", id_hash(s, "sh_", target_session, 24.)?)?;
            if legacy && capacity(s, src.get(c"dirId")?)? {
                then(
                    port(
                        s,
                        c"ensureTaskSlot",
                        &[src.get(c"dirId")?, arr(s, &[src.get(c"id")?])?],
                    )?,
                    f,
                    run_barrier,
                )
            } else {
                run_barrier(f, &mut [])
            }
        })?;
        let pending = recover(pending, f, |f, a| {
            let s = frame_owner(f)?;
            let error = a[0];
            let message = error.optional(c"message")?;
            let code = error.optional(c"code")?;
            if error.instance_of(s.global()?.get(c"Error")?)?
                && call(
                    s.global()?
                        .get(c"RegExp")?
                        .construct(&[text(s, "^code_[a-z_]{1,60}$")?])?,
                    c"test",
                    &[message],
                )?
                .truthy()?
                && (!code.truthy()?
                    || code.is_string("GenericFailure")?
                    || (code.equals(message)? && !error.get(c"status")?.truthy()?))
            {
                error.set(c"code", message)?;
                error.set(c"status", num(s, 409.)?)?;
            }
            let saved = get(s, "task-separation", f.get(c"id")?)?;
            if saved.truthy()?
                && (saved.get(c"state")?.is_string("pending")?
                    || saved.get(c"state")?.is_string("kept")?)
            {
                set(
                    s,
                    "task-separation",
                    f.get(c"id")?,
                    patch(
                        saved,
                        &[
                            ("phase", text(s, "blocked")?),
                            (
                                "lastError",
                                fields(s, &[("code", safe_code(error, "separation_failed")?)])?,
                            ),
                        ],
                    )?,
                )?;
            }
            changed(s, f.get(c"sessionId")?)?;
            Err(error.throw_error())
        })?;
        flight(s, id, pending)
    })
}
fn heal_next<'a>(f: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let s = frame_owner(f)?;
    let rows = f.get(c"rows")?;
    let mut i = f.get(c"index")?.number()? as u32;
    while (i as usize) < length(rows)? {
        let suggestion = rows.element(i)?;
        i += 1;
        f.set(c"index", num(f, i as f64)?)?;
        f.set(c"suggestion", suggestion)?;
        let attempt = async_result(s, || {
            let task = if suggestion.get(c"taskId")?.truthy()? {
                get(s, "task", suggestion.get(c"taskId")?)?
            } else {
                null(s)?
            };
            if !task.optional(c"sessionId")?.truthy()?
                || !dep(s, c"getRecord", &[task.get(c"sessionId")?])?.truthy()?
            {
                return undef(s);
            }
            then(
                visible(s, suggestion.get(c"sessionId")?, suggestion, task)?,
                f,
                |f, _| {
                    f.set(c"healed", num(f, f.get(c"healed")?.number()? + 1.)?)?;
                    undef(f)
                },
            )
        })?;
        let attempt = recover(attempt, f, |f, a| {
            let s = frame_owner(f)?;
            call(
                s.global()?.get(c"console")?,
                c"warn",
                &[
                    text(s, "[task-separation] heal failed")?,
                    f.get(c"suggestion")?.get(c"id")?,
                    a[0].get(c"message")?,
                ],
            )?;
            undef(s)
        })?;
        return then(attempt, f, heal_next);
    }
    fields(s, &[("ok", flag(s, true)?), ("healed", f.get(c"healed")?)])
}
pub(super) fn create<'a>(p: L<'a>, deps: L<'a>) -> Result<L<'a>> {
    let deps = capture(
        deps,
        &[
            c"store",
            c"getRecord",
            c"getHistory",
            c"getExecution",
            c"createExecution",
            c"indexTask",
            c"ports",
            c"ownerOf",
            c"roles",
        ],
    )?;
    let s = state(p, deps)?;
    methods(
        s,
        &[
            ("propose", 3, |s, a| propose(s, a[0], a[1], a[2])),
            ("latest", 1, |s, a| {
                let rows = filter(rows(s, "task-separation")?, |r| {
                    r.get(c"sessionId")?.equals(a[0])
                })?;
                let row = call(rows, c"at", &[num(s, -1.)?])?;
                if !row.truthy()? || !row.get(c"state")?.is_string("pending")? {
                    null(s)
                } else {
                    public(s, row)
                }
            }),
            ("forTask", 1, |s, a| {
                or!(
                    call(
                        filter(rows(s, "task-separation")?, |r| {
                            Ok(r.get(c"sourceTaskId")?.equals(a[0])?
                                || r.get(c"taskId")?.equals(a[0])?)
                        })?,
                        c"at",
                        &[num(s, -1.)?],
                    )?,
                    null(s)?,
                )
            }),
            ("decide", 3, |s, a| decide(s, a[0], a[1], a[2])),
            ("heal", 0, |s, _| {
                async_result(s, || {
                    heal_next(
                        frame(
                            s,
                            &[
                                (
                                    "rows",
                                    filter(rows(s, "task-separation")?, |r| {
                                        r.get(c"state")?.is_string("separated")
                                    })?,
                                ),
                                ("index", num(s, 0.)?),
                                ("healed", num(s, 0.)?),
                            ],
                        )?,
                        &mut [],
                    )
                })
            }),
        ],
    )
}
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    methods(p, &[("createTaskSeparation", 1, |p, a| create(p, a[0]))])
}

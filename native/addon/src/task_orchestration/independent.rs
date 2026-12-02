use super::*;
const TERMINAL: &[&str] = &["applied", "cancelled", "failed"];
fn terminal(op: L<'_>) -> Result<bool> {
    Ok(TERMINAL.contains(&fold_string(op.get(c"state")?)?.as_str()))
}
fn listing<'a>(s: L<'a>, filter_by: L<'a>) -> Result<L<'a>> {
    sort_newest(
        filter(rows(s, "independent")?, |op| {
            if !filter_by.truthy()? {
                return Ok(true);
            }
            for k in [c"taskId", c"shellId"] {
                let id = filter_by.get(k)?;
                if id.truthy()? && !op.get(k)?.equals(id)? {
                    return Ok(false);
                }
            }
            Ok(true)
        })?,
        "createdAt",
    )
}
fn lookup<'a>(s: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let op = get(s, "independent", string(or!(id, text(s, "")?)?)?)?;
    if !op.truthy()? {
        return Err(failure(
            s,
            "continuation_not_found",
            "Continuation request not found",
            404.,
        )?);
    }
    Ok(op)
}
fn public(op: L<'_>) -> Result<L<'_>> {
    if !op.truthy()? {
        return null(op);
    }
    let out = pick(
        op,
        &[
            c"id",
            c"taskId",
            c"shellId",
            c"state",
            c"sourceSessionId",
            c"createdAt",
            c"updatedAt",
        ],
    )?;
    for k in [
        c"phase",
        c"reason",
        c"targetSessionId",
        c"detail",
        c"manifest",
        c"cleanup",
        c"error",
        c"appliedAt",
        c"cancelledAt",
    ] {
        out.set(k, or!(op.get(k)?, null(op)?)?)?;
    }
    out.set(c"epoch", or!(op.get(c"epoch")?, num(op, 1.)?)?)?;
    let events = op.get(c"events")?;
    out.set(
        c"events",
        slice(
            if events.is_array()? {
                events
            } else {
                array(op)?
            },
            -20.,
            None,
        )?,
    )?;
    out.set(
        c"capabilities",
        fields(
            op,
            &[
                ("cancel", flag(op, !terminal(op)?)?),
                ("apply", flag(op, op.get(c"state")?.is_string("ready")?)?),
                (
                    "retry",
                    flag(op, op.get(c"state")?.is_string("needs_attention")?)?,
                ),
            ],
        )?,
    )?;
    Ok(out)
}
fn save<'a>(s: L<'a>, op: L<'a>, note: L<'a>) -> Result<L<'a>> {
    let events = if note.truthy()? {
        let old = op.get(c"events")?;
        let events = if old.is_array()? {
            slice(old, 0., None)?
        } else {
            array(s)?
        };
        push(
            events,
            patch(fields(s, &[("at", time(s)?)])?, &[]).and_then(|r| {
                r.spread_from(note)?;
                Ok(r)
            })?,
        )?;
        slice(events, -20., None)?
    } else {
        op.get(c"events")?
    };
    let next = patch(op, &[("events", events), ("updatedAt", time(s)?)])?;
    set(s, "independent", next.get(c"id")?, next)?;
    if let Err(error) = opt(
        s,
        c"onContinuationChanged",
        &[next.get(c"taskId")?, next.get(c"id")?],
    ) {
        let e = caught(s, &error)?;
        warn(
            s,
            "[task-continuation] notification failed",
            e.get(c"message")?,
        )?;
    }
    Ok(next)
}
fn event<'a>(s: L<'a>, kind: &str) -> Result<L<'a>> {
    fields(s, &[("type", text(s, kind)?)])
}
fn independent<'a>(s: L<'a>, task: L<'a>, owner: L<'a>) -> Result<bool> {
    let owner = if owner.undefined()? {
        dep(s, c"ownerOf", &[task])?
    } else {
        owner
    };
    Ok(owner.truthy()?
        && task.get(c"sessionId")?.truthy()?
        && !task
            .get(c"sessionId")?
            .equals(owner.get(c"sourceSessionId")?)?)
}
fn users<'a>(s: L<'a>, sid: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let id = string(or!(sid, text(s, "")?)?)?;
    if !id.truthy()? {
        return array(s);
    }
    let excluded = with_default(options.get(c"excludeTaskId")?, null(s)?)?;
    if callable(d(s)?.get(c"ports")?.get(c"executionUsers")?)? {
        return slice(
            empty_or(port(s, c"executionUsers", &[id, excluded])?)?,
            0.,
            Some(10.),
        );
    }
    let users = map(
        filter(rows(s, "task")?, |r| {
            Ok(!r.get(c"id")?.equals(excluded)?
                && r.get(c"sessionId")?.equals(id)?
                && !opt(s, c"isDeletedTask", &[r.get(c"id")?])?.truthy()?)
        })?,
        |r| r.get(c"id"),
    )?;
    let bound = dep(s, c"getRecord", &[id])?.optional(c"taskBoundTaskId")?;
    if bound.truthy()? && !bound.equals(excluded)? && !has(users, bound)? {
        push(users, bound)?;
    }
    slice(users, 0., Some(10.))
}
fn blocked<'a>(s: L<'a>, state: &str, reason: &str) -> Result<L<'a>> {
    fields(
        s,
        &[("state", text(s, state)?), ("reason", text(s, reason)?)],
    )
}
fn blocker<'a>(s: L<'a>, task: L<'a>) -> Result<L<'a>> {
    async_result(s, || {
        if opt(s, c"isDeletedTask", &[task.get(c"id")?])?.truthy()? {
            return blocked(s, "needs_attention", "task_deleted");
        }
        if opt(s, c"getTask", &[task.get(c"id")?])?
            .optional(c"status")?
            .is_string("archived")?
        {
            return blocked(s, "needs_attention", "task_archived");
        }
        if opt(s, c"isTaskLifecycleBusy", &[task.get(c"id")?])?.truthy()? {
            return blocked(s, "waiting", "task_busy");
        }
        then(
            dep(s, c"getExecution", &[task.get(c"sessionId")?])?,
            frame(s, &[("task", task)])?,
            |f, a| {
                let s = frame_owner(f)?;
                let state = or!(a[0], fields(s, &[])?)?;
                let task = f.get(c"task")?;
                if state.get(c"pending")?.truthy()? {
                    return blocked(s, "waiting", "awaiting_answer");
                }
                if !state.get(c"busy")?.is_false()? {
                    return blocked(s, "waiting", "turn_busy");
                }
                if length(empty_or(state.get(c"queue")?.optional(c"queued")?)?)? > 0 {
                    return blocked(s, "waiting", "queued_work");
                }
                let baseline =
                    if callable(d(s)?.get(c"ports")?.get(c"captureIndependentBaseline")?)? {
                        port(s, c"captureIndependentBaseline", &[task])?
                    } else {
                        fields(
                            s,
                            &[
                                ("ok", flag(s, false)?),
                                ("reason", text(s, "workspace_probe_unavailable")?),
                            ],
                        )?
                    };
                then(baseline, f, |f, a| {
                    let s = frame_owner(f)?;
                    let baseline = a[0];
                    if !baseline.optional(c"ok")?.truthy()? {
                        let reason = or!(
                            baseline.optional(c"reason")?,
                            text(s, "workspace_unavailable")?,
                        )?;
                        return fields(
                            s,
                            &[
                                (
                                    "state",
                                    text(
                                        s,
                                        if reason.is_string("directory_missing")? {
                                            "needs_attention"
                                        } else {
                                            "waiting"
                                        },
                                    )?,
                                ),
                                ("reason", reason),
                            ],
                        );
                    }
                    if baseline.get(c"dirty")?.truthy()? {
                        return blocked(s, "waiting", "uncommitted_changes");
                    }
                    if baseline.get(c"ahead")?.number()? > 0. {
                        return patch(
                            blocked(s, "waiting", "undelivered_changes")?,
                            &[("detail", fields(s, &[("ahead", baseline.get(c"ahead")?)])?)],
                        );
                    }
                    if callable(d(s)?.get(c"hasCapacity")?)? {
                        return then(dep(s, c"hasCapacity", &[f.get(c"task")?])?, s, |s, a| {
                            if a[0].truthy()? {
                                null(s)
                            } else {
                                blocked(s, "waiting", "capacity")
                            }
                        });
                    }
                    null(s)
                })
            },
        )
    })
}
fn prepare<'a>(s: L<'a>, task: L<'a>, op: L<'a>) -> Result<L<'a>> {
    let current = save(
        s,
        patch(
            op,
            &[
                ("state", text(s, "preparing")?),
                ("phase", text(s, "preparing")?),
                ("reason", null(s)?),
                ("error", null(s)?),
            ],
        )?,
        event(s, "preparing")?,
    )?;
    let f = frame(s, &[("task", task), ("op", op), ("current", current)])?;
    let pending = async_result(s, || {
        then(
            port(s, c"captureIndependentBaseline", &[task])?,
            f,
            |f, a| {
                let s = frame_owner(f)?;
                let baseline = a[0];
                let task = f.get(c"task")?;
                let op = f.get(c"op")?;
                if !baseline.optional(c"ok")?.truthy()? {
                    return Err(fail(
                        s,
                        &fold_string(or!(
                            baseline.optional(c"reason")?,
                            text(s, "workspace_unavailable")?,
                        )?)?,
                    )?);
                }
                let short = call(
                    string(task.get(c"id")?)?,
                    c"replace",
                    &[
                        s.global()?
                            .get(c"RegExp")?
                            .construct(&[text(s, "^tsk_")?])?,
                        text(s, "")?,
                    ],
                )?;
                let target = or!(
                    op.get(c"targetSessionId")?,
                    text(
                        s,
                        &format!(
                            "task-{}-x{}",
                            fold_string(slice(short, 0., Some(20.))?)?,
                            fold_string(op.get(c"epoch")?)?
                        ),
                    )?,
                )?;
                let owned = filter(
                    empty_or(dep(s, c"getHistory", &[task.get(c"sessionId")?])?)?,
                    |m| m.get(c"taskId")?.equals(task.get(c"id")?),
                )?;
                let history = b(s, c"taskShellPorts")?.get(c"historyContext")?;
                let snapshot = if length(owned)? > 0 {
                    call(
                        history,
                        c"historySnapshot",
                        &[task.get(c"id")?, slice(owned, -10., None)?],
                    )?
                } else {
                    null(s)?
                };
                let manifest = fields(
                    s,
                    &[
                        ("codeCommit", baseline.get(c"commit")?),
                        ("baseBranch", or!(baseline.get(c"baseBranch")?, null(s)?)?),
                        ("sourceSessionId", baseline.get(c"sourceSessionId")?),
                        (
                            "sourceWorkspace",
                            or!(baseline.get(c"sourceWorkspace")?, null(s)?)?,
                        ),
                        (
                            "attributionRevision",
                            or!(task.get(c"cursorVersion")?, null(s)?)?,
                        ),
                        (
                            "roleSnapshotId",
                            or!(
                                optional(d(s)?.get(c"roles")?, c"snapshot", &[task.get(c"id")?])?,
                                null(s)?,
                            )?,
                        ),
                        ("snapshotId", or!(snapshot.optional(c"hash")?, null(s)?)?),
                        (
                            "importedMessages",
                            if snapshot.truthy()? {
                                map(slice(owned, -10., None)?, |m| {
                                    key_pair(task.get(c"sessionId")?, m.get(c"id")?)
                                })?
                            } else {
                                array(s)?
                            },
                        ),
                    ],
                )?;
                let current = save(
                    s,
                    patch(
                        f.get(c"current")?,
                        &[
                            ("targetSessionId", target),
                            ("epoch", op.get(c"epoch")?),
                            ("manifest", manifest),
                        ],
                    )?,
                    patch(
                        event(s, "manifest")?,
                        &[("commit", baseline.get(c"commit")?)],
                    )?,
                )?;
                f.set(c"current", current)?;
                if snapshot.truthy()? {
                    set(s, "snapshot", snapshot.get(c"hash")?, snapshot)?;
                }
                if !dep(s, c"getRecord", &[target])?.truthy()? {
                    let snapshots = empty_or(task.get(c"snapshotIds")?)?;
                    let snapshots = if snapshot.truthy()? {
                        call(snapshots, c"concat", &[arr(s, &[snapshot.get(c"hash")?])?])?
                    } else {
                        snapshots
                    };
                    let input = patch(
                        task,
                        &[
                            ("sessionId", target),
                            ("ready", flag(s, false)?),
                            ("snapshotIds", snapshots),
                            (
                                "forkBaseline",
                                fields(
                                    s,
                                    &[
                                        ("commit", baseline.get(c"commit")?),
                                        ("branch", or!(baseline.get(c"branch")?, null(s)?)?),
                                        ("sourceSessionId", task.get(c"sessionId")?),
                                        (
                                            "sourceWorkspace",
                                            or!(baseline.get(c"sourceWorkspace")?, null(s)?)?,
                                        ),
                                    ],
                                )?,
                            ),
                        ],
                    )?;
                    return then(
                        dep(s, c"createExecution", &[input, task.get(c"runtime")?])?,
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
                            let current = save(
                                s,
                                patch(
                                    f.get(c"current")?,
                                    &[
                                        ("created", flag(s, true)?),
                                        ("baseline", or!(created.get(c"baseline")?, null(s)?)?),
                                    ],
                                )?,
                                patch(
                                    event(s, "execution_created")?,
                                    &[(
                                        "targetSessionId",
                                        f.get(c"current")?.get(c"targetSessionId")?,
                                    )],
                                )?,
                            )?;
                            save(
                                s,
                                patch(
                                    current,
                                    &[
                                        ("state", text(s, "ready")?),
                                        ("phase", text(s, "ready")?),
                                        ("reason", null(s)?),
                                        ("error", null(s)?),
                                    ],
                                )?,
                                event(s, "ready")?,
                            )
                        },
                    );
                }
                save(
                    s,
                    patch(
                        current,
                        &[
                            ("state", text(s, "ready")?),
                            ("phase", text(s, "ready")?),
                            ("reason", null(s)?),
                            ("error", null(s)?),
                        ],
                    )?,
                    event(s, "ready")?,
                )
            },
        )
    })?;
    recover(pending, f, |f, a| {
        let s = frame_owner(f)?;
        let code = safe_code(a[0], "continuation_failed")?;
        save(
            s,
            patch(
                f.get(c"current")?,
                &[
                    ("state", text(s, "needs_attention")?),
                    ("phase", text(s, "prepare_failed")?),
                    ("reason", code),
                    ("error", fields(s, &[("code", code)])?),
                ],
            )?,
            patch(event(s, "prepare_failed")?, &[("code", code)])?,
        )
    })
}
fn advance<'a>(s: L<'a>, id: L<'a>) -> Result<L<'a>> {
    async_result(s, || {
        let current = get(s, "independent", string(or!(id, text(s, "")?)?)?)?;
        if !current.truthy()? || terminal(current)? {
            return Ok(current);
        }
        let pending = call(s.get(c"flights")?, c"get", &[current.get(c"id")?])?;
        if pending.truthy()? {
            return Ok(pending);
        }
        let f = frame(s, &[("current", current)])?;
        let run = async_result(s, || {
            let task = get(s, "task", current.get(c"taskId")?)?;
            f.set(c"task", task)?;
            if !task.truthy()? {
                if time(s)?.number()? - zero(current.get(c"createdAt")?)? < 60000. {
                    return save(
                        s,
                        patch(
                            current,
                            &[
                                ("state", text(s, "waiting")?),
                                ("reason", text(s, "task_pending")?),
                            ],
                        )?,
                        undef(s)?,
                    );
                }
                return save(
                    s,
                    patch(
                        current,
                        &[
                            ("state", text(s, "needs_attention")?),
                            ("phase", text(s, "task_missing")?),
                            ("reason", text(s, "task_unknown")?),
                            ("error", fields(s, &[("code", text(s, "task_not_found")?)])?),
                        ],
                    )?,
                    event(s, "task_missing")?,
                );
            }
            if independent(s, task, undef(s)?)? {
                return save(
                    s,
                    patch(
                        current,
                        &[
                            ("state", text(s, "failed")?),
                            ("phase", text(s, "already_independent")?),
                            ("reason", text(s, "already_independent")?),
                            (
                                "error",
                                fields(s, &[("code", text(s, "already_independent")?)])?,
                            ),
                        ],
                    )?,
                    event(s, "already_independent")?,
                );
            }
            then(blocker(s, task)?, f, |f, a| {
                let s = frame_owner(f)?;
                let blocked = a[0];
                let current = f.get(c"current")?;
                if blocked.truthy()? {
                    return save(
                        s,
                        patch(
                            current,
                            &[
                                ("state", blocked.get(c"state")?),
                                (
                                    "phase",
                                    text(
                                        s,
                                        if blocked.get(c"state")?.is_string("waiting")? {
                                            "waiting"
                                        } else {
                                            "blocked"
                                        },
                                    )?,
                                ),
                                ("reason", blocked.get(c"reason")?),
                                ("detail", or!(blocked.get(c"detail")?, null(s)?)?),
                                (
                                    "error",
                                    if blocked.get(c"state")?.is_string("needs_attention")? {
                                        fields(s, &[("code", blocked.get(c"reason")?)])?
                                    } else {
                                        null(s)?
                                    },
                                ),
                            ],
                        )?,
                        undef(s)?,
                    );
                }
                prepare(s, f.get(c"task")?, current)
            })
        })?;
        let run = recover(run, f, |f, a| {
            let s = frame_owner(f)?;
            let code = safe_code(a[0], "continuation_failed")?;
            save(
                s,
                patch(
                    f.get(c"current")?,
                    &[
                        ("state", text(s, "needs_attention")?),
                        ("phase", text(s, "failed")?),
                        ("reason", code),
                        ("error", fields(s, &[("code", code)])?),
                    ],
                )?,
                patch(event(s, "error")?, &[("code", code)])?,
            )
        })?;
        flight(s, current.get(c"id")?, run)
    })
}
fn request<'a>(s: L<'a>, shell: L<'a>, id: L<'a>, options: L<'a>) -> Result<L<'a>> {
    async_result(s, || {
        let client = options.get(c"clientMsgId")?;
        if !valid_id(client)? {
            return Err(failure(s, "invalid_input", "invalid clientMsgId", 400.)?);
        }
        if !get(s, "shell", string(or!(shell, text(s, "")?)?)?)?.truthy()? {
            return Err(failure(
                s,
                "task_shell_not_found",
                "Task shell not found",
                404.,
            )?);
        }
        if !get(s, "link", key_pair(shell, id)?)?.truthy()? {
            return Err(failure(
                s,
                "task_not_linked",
                "This task is not part of the conversation",
                403.,
            )?);
        }
        let task = get(s, "task", string(or!(id, text(s, "")?)?)?)?;
        if !task.truthy()? {
            return Err(failure(s, "task_not_found", "Task not found", 404.)?);
        }
        let key = id_hash(s, "ind_", arr(s, &[task.get(c"id")?, client])?, 32.)?;
        let existing = get(s, "independent", key)?;
        if existing.truthy()? {
            return public(existing);
        }
        let open = find(
            listing(s, fields(s, &[("taskId", task.get(c"id")?)])?)?,
            |r| Ok(!terminal(r)?),
        )?;
        if open.truthy()? {
            return public(open);
        }
        if independent(s, task, undef(s)?)? {
            return Err(failure(
                s,
                "already_independent",
                "This task already has its own execution",
                409.,
            )?);
        }
        if opt(s, c"isDeletedTask", &[task.get(c"id")?])?.truthy()? {
            return Err(failure(s, "task_not_found", "Task not found", 404.)?);
        }
        let op = save(
            s,
            fields(
                s,
                &[
                    ("id", key),
                    ("taskId", task.get(c"id")?),
                    ("shellId", shell),
                    ("sourceSessionId", task.get(c"sessionId")?),
                    ("epoch", num(s, zero(task.get(c"executionEpoch")?)? + 1.)?),
                    ("state", text(s, "requested")?),
                    ("phase", text(s, "requested")?),
                    ("events", array(s)?),
                    ("clientMsgId", client),
                    ("createdAt", time(s)?),
                ],
            )?,
            event(s, "requested")?,
        )?;
        then(advance(s, op.get(c"id")?)?, s, |_, a| public(a[0]))
    })
}
fn apply<'a>(s: L<'a>, id: L<'a>) -> Result<L<'a>> {
    async_result(s, || {
        let op = lookup(s, id)?;
        if op.get(c"state")?.is_string("applied")? {
            return public(op);
        }
        if !op.get(c"state")?.is_string("ready")? {
            return Err(failure(
                s,
                "continuation_not_ready",
                "This request is not ready to apply",
                409.,
            )?);
        }
        let pending = call(s.get(c"flights")?, c"get", &[op.get(c"id")?])?;
        if pending.truthy()? {
            return then(pending, frame(s, &[("id", op.get(c"id")?)])?, |f, _| {
                apply(frame_owner(f)?, f.get(c"id")?)
            });
        }
        let task = get(s, "task", op.get(c"taskId")?)?;
        if !task.truthy()? {
            return Err(failure(s, "task_not_found", "Task not found", 404.)?);
        }
        if !task
            .get(c"sessionId")?
            .equals(op.get(c"sourceSessionId")?)?
        {
            return Err(failure(
                s,
                "continuation_source_changed",
                "This task already moved to another execution",
                409.,
            )?);
        }
        call(s.get(c"switching")?, c"add", &[op.get(c"sourceSessionId")?])?;
        let f = frame(s, &[("op", op), ("task", task)])?;
        let pending = async_result(s, || {
            then(
                dep(s, c"getExecution", &[task.get(c"sessionId")?])?,
                f,
                |f, a| {
                    let s = frame_owner(f)?;
                    let op = f.get(c"op")?;
                    let task = f.get(c"task")?;
                    let state = or!(a[0], fields(s, &[])?)?;
                    if state.get(c"pending")?.truthy()?
                        || !state.get(c"busy")?.is_false()?
                        || length(empty_or(state.get(c"queue")?.optional(c"queued")?)?)? > 0
                    {
                        return Err(failure(
                            s,
                            "turn_busy",
                            "Wait for the running work to finish before switching",
                            409.,
                        )?);
                    }
                    let target = dep(s, c"getRecord", &[op.get(c"targetSessionId")?])?;
                    if !target.truthy()?
                        || !target.get(c"taskBoundTaskId")?.equals(task.get(c"id")?)?
                    {
                        return Err(failure(
                            s,
                            "continuation_target_missing",
                            "The prepared execution is gone",
                            409.,
                        )?);
                    }
                    let role = op.get(c"manifest")?.optional(c"roleSnapshotId")?;
                    let roles = d(s)?.get(c"roles")?;
                    if role.truthy()?
                        && callable(roles.optional(c"current")?)?
                        && !call(
                            text(s, "role_")?,
                            c"concat",
                            &[hash(s, call(roles, c"current", &[task.get(c"id")?])?)?],
                        )?
                        .equals(role)?
                    {
                        f.set(c"conflict", flag(s, true)?)?;
                        return public(save(
                            s,
                            patch(
                                op,
                                &[
                                    ("state", text(s, "needs_attention")?),
                                    ("phase", text(s, "snapshot_conflict")?),
                                    ("reason", text(s, "role_snapshot_changed")?),
                                    (
                                        "error",
                                        fields(s, &[("code", text(s, "role_snapshot_changed")?)])?,
                                    ),
                                ],
                            )?,
                            event(s, "snapshot_conflict")?,
                        )?);
                    }
                    transaction(s, f, |f, _| {
                        let s = frame_owner(f)?;
                        let op = f.get(c"op")?;
                        let task = f.get(c"task")?;
                        let fresh = get(s, "task", task.get(c"id")?)?;
                        if !fresh.truthy()?
                            || !fresh
                                .get(c"sessionId")?
                                .equals(op.get(c"sourceSessionId")?)?
                        {
                            return Err(failure(
                                s,
                                "continuation_source_changed",
                                "This task already moved to another execution",
                                409.,
                            )?);
                        }
                        let old = fresh.get(c"previousExecutions")?;
                        let previous =
                            slice(if old.is_array()? { old } else { array(s)? }, -4., None)?;
                        push(
                            previous,
                            fields(
                                s,
                                &[
                                    ("sessionId", op.get(c"sourceSessionId")?),
                                    ("at", time(s)?),
                                    ("reason", text(s, "independent-continue")?),
                                ],
                            )?,
                        )?;
                        let next = patch(
                            fresh,
                            &[
                                ("sessionId", op.get(c"targetSessionId")?),
                                ("ready", flag(s, true)?),
                                ("executionEpoch", op.get(c"epoch")?),
                                ("independentAt", time(s)?),
                                ("previousExecutions", previous),
                                (
                                    "independentFrom",
                                    fields(
                                        s,
                                        &[
                                            ("sessionId", op.get(c"sourceSessionId")?),
                                            (
                                                "codeCommit",
                                                or!(
                                                    op.get(c"manifest")?.optional(c"codeCommit")?,
                                                    null(s)?,
                                                )?,
                                            ),
                                            (
                                                "sourceWorkspace",
                                                or!(
                                                    op.get(c"manifest")?
                                                        .optional(c"sourceWorkspace")?,
                                                    null(s)?,
                                                )?,
                                            ),
                                        ],
                                    )?,
                                ),
                            ],
                        )?;
                        if fresh
                            .get(c"chatSessionId")?
                            .equals(op.get(c"sourceSessionId")?)?
                        {
                            next.set(c"chatSessionId", op.get(c"targetSessionId")?)?;
                        }
                        set(s, "task", fresh.get(c"id")?, next)?;
                        set(
                            s,
                            "link",
                            key_pair(op.get(c"shellId")?, fresh.get(c"id")?)?,
                            fields(
                                s,
                                &[
                                    ("shellId", op.get(c"shellId")?),
                                    ("taskId", fresh.get(c"id")?),
                                ],
                            )?,
                        )?;
                        save(
                            s,
                            patch(
                                op,
                                &[
                                    ("state", text(s, "applied")?),
                                    ("phase", text(s, "applied")?),
                                    ("appliedAt", time(s)?),
                                    ("reason", null(s)?),
                                    ("error", null(s)?),
                                ],
                            )?,
                            event(s, "applied")?,
                        )
                    })
                },
            )
        })?;
        let released = call(
            pending,
            c"finally",
            &[function(f, "releaseSwitch", 0, 0, |f, _| {
                call(
                    frame_owner(f)?.get(c"switching")?,
                    c"delete",
                    &[f.get(c"op")?.get(c"sourceSessionId")?],
                )?;
                undef(f)
            })?],
        )?;
        then(released, f, |f, a| {
            if f.get(c"conflict")?.truthy()? {
                return Ok(a[0]);
            }
            f.set(c"applied", a[0])?;
            let s = frame_owner(f)?;
            let indexed = recover(
                async_result(s, || {
                    dep(
                        s,
                        c"indexTask",
                        &[get(s, "task", f.get(c"task")?.get(c"id")?)?],
                    )
                })?,
                s,
                |s, a| {
                    warn(
                        s,
                        "[task-continuation] re-index failed",
                        a[0].get(c"message")?,
                    )?;
                    undef(s)
                },
            )?;
            then(indexed, f, |f, _| public(f.get(c"applied")?))
        })
    })
}
fn cancel_finish<'a>(f: L<'a>, cleanup: L<'a>) -> Result<L<'a>> {
    let s = frame_owner(f)?;
    public(save(
        s,
        patch(
            f.get(c"op")?,
            &[
                ("state", text(s, "cancelled")?),
                ("phase", text(s, "cancelled")?),
                ("cancelledAt", time(s)?),
                ("cleanup", cleanup),
                ("reason", null(s)?),
            ],
        )?,
        patch(event(s, "cancelled")?, &[("cleanup", cleanup)])?,
    )?)
}
fn cancel<'a>(s: L<'a>, id: L<'a>) -> Result<L<'a>> {
    async_result(s, || {
        let op = lookup(s, id)?;
        if op.get(c"state")?.is_string("cancelled")? {
            return public(op);
        }
        if op.get(c"state")?.is_string("applied")? {
            return Err(failure(
                s,
                "continuation_applied",
                "An applied switch is not cancelled",
                409.,
            )?);
        }
        let f = frame(s, &[("op", op)])?;
        if op.get(c"targetSessionId")?.truthy()? && op.get(c"created")?.is_true()? {
            let record = dep(s, c"getRecord", &[op.get(c"targetSessionId")?])?;
            f.set(c"record", record)?;
            let pending = if record.truthy()? {
                dep(s, c"getExecution", &[op.get(c"targetSessionId")?])?
            } else {
                null(s)?
            };
            return then(pending, f, |f, a| {
                let s = frame_owner(f)?;
                let op = f.get(c"op")?;
                let state = or!(a[0], fields(s, &[])?)?;
                let users = users(
                    s,
                    op.get(c"targetSessionId")?,
                    fields(s, &[("excludeTaskId", op.get(c"taskId")?)])?,
                )?;
                let used = !f.get(c"record")?.truthy()?
                    || length(users)? > 0
                    || !state.get(c"busy")?.is_false()?
                    || state.get(c"pending")?.truthy()?
                    || length(empty_or(state.get(c"queue")?.optional(c"queued")?)?)? > 0
                    || length(empty_or(dep(
                        s,
                        c"getHistory",
                        &[op.get(c"targetSessionId")?],
                    )?)?)?
                        > 0;
                if length(users)? > 0 {
                    f.set(
                        c"op",
                        patch(op, &[("detail", fields(s, &[("tasks", users)])?)])?,
                    )?;
                }
                if used {
                    return cancel_finish(f, text(s, "kept")?);
                }
                then(
                    opt(
                        s,
                        c"discardExecution",
                        &[
                            op.get(c"targetSessionId")?,
                            fields(s, &[("taskId", op.get(c"taskId")?)])?,
                        ],
                    )?,
                    f,
                    |f, a| {
                        let cleanup = if a[0].optional(c"ok")?.is_false()? {
                            call(
                                text(f, "kept:")?,
                                c"concat",
                                &[or!(a[0].get(c"code")?, text(f, "refused")?)?],
                            )?
                        } else {
                            text(f, "removed")?
                        };
                        cancel_finish(f, cleanup)
                    },
                )
            });
        }
        cancel_finish(
            f,
            text(
                s,
                if op.get(c"targetSessionId")?.truthy()? {
                    "kept"
                } else {
                    "none"
                },
            )?,
        )
    })
}
fn tick_next<'a>(f: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let i = f.get(c"index")?.number()? as u32;
    let rows = f.get(c"rows")?;
    if i as usize >= length(rows)? {
        return undef(f);
    }
    f.set(c"index", num(f, i as f64 + 1.)?)?;
    let s = frame_owner(f)?;
    let pending = recover(advance(s, rows.element(i)?.get(c"id")?)?, s, |s, a| {
        warn(
            s,
            "[task-continuation] tick failed",
            safe_code(a[0], "continuation_failed")?,
        )?;
        undef(s)
    })?;
    then(pending, f, tick_next)
}
fn tick(s: L<'_>) -> Result<L<'_>> {
    async_result(s, || {
        tick_next(
            frame(
                s,
                &[
                    (
                        "rows",
                        filter(listing(s, undef(s)?)?, |r| {
                            Ok(["requested", "waiting", "preparing"]
                                .contains(&fold_string(r.get(c"state")?)?.as_str()))
                        })?,
                    ),
                    ("index", num(s, 0.)?),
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
            c"getRecord",
            c"getHistory",
            c"getExecution",
            c"createExecution",
            c"indexTask",
            c"ports",
            c"ownerOf",
            c"roles",
            c"hasCapacity",
        ],
    )?;
    let s = state(p, deps)?;
    s.set(
        c"now",
        or!(
            deps.get(c"ports")?.get(c"now")?,
            function(p, "now", 0, 0, |p, _| clock(p))?,
        )?,
    )?;
    s.set(c"switching", p.global()?.get(c"Set")?.construct(&[])?)?;
    defaulted_methods(
        s,
        &[
            ("request", 2, 3, |s, a| {
                request(s, a[0], a[1], default_object(a[2])?)
            }),
            ("advance", 1, 1, |s, a| advance(s, a[0])),
            ("prepare", 2, 2, |s, a| {
                async_result(s, || prepare(s, a[0], a[1]))
            }),
            ("apply", 1, 1, |s, a| apply(s, a[0])),
            ("cancel", 1, 1, |s, a| cancel(s, a[0])),
            ("retry", 1, 1, |s, a| {
                async_result(s, || {
                    let op = lookup(s, a[0])?;
                    if !op.get(c"state")?.is_string("needs_attention")? {
                        return Err(failure(
                            s,
                            "continuation_not_retryable",
                            "Only a blocked request can be retried",
                            409.,
                        )?);
                    }
                    save(
                        s,
                        patch(
                            op,
                            &[
                                ("state", text(s, "requested")?),
                                ("phase", text(s, "requested")?),
                                ("reason", null(s)?),
                                ("error", null(s)?),
                                ("detail", null(s)?),
                            ],
                        )?,
                        event(s, "retry")?,
                    )?;
                    then(advance(s, op.get(c"id")?)?, s, |_, a| public(a[0]))
                })
            }),
            ("tick", 0, 0, |s, _| tick(s)),
            ("start", 0, 1, |s, a| {
                if s.get(c"timer")?.truthy()? {
                    return undef(s);
                }
                start_timer(s, with_default(a[0], num(s, 20000.)?)?, |s, _| {
                    tick(s)?;
                    undef(s)
                })?;
                let first = call(
                    pick(s.get(c"ports")?, &[c"setTimeout"])?,
                    c"setTimeout",
                    &[
                        function(s, "tick", 0, 0, |s, _| {
                            tick(s)?;
                            undef(s)
                        })?,
                        num(s, 8000.)?,
                    ],
                )?;
                if callable(first.get(c"unref")?)? {
                    call(first, c"unref", &[])?;
                }
                undef(s)
            }),
            ("stop", 0, 0, |s, _| stop_timer(s)),
            ("list", 1, 1, |s, a| listing(s, a[0])),
            ("get", 1, 1, |s, a| lookup(s, a[0])),
            ("publicOp", 1, 1, |_, a| public(a[0])),
            ("isIndependent", 1, 2, |s, a| {
                flag(s, independent(s, a[0], a[1])?)
            }),
            ("isSwitching", 1, 1, |s, a| {
                call(
                    s.get(c"switching")?,
                    c"has",
                    &[string(or!(a[0], text(s, "")?)?)?],
                )
            }),
            ("tasksUsingExecution", 1, 2, |s, a| {
                users(s, a[0], default_object(a[1])?)
            }),
        ],
    )
}
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    fields(
        p,
        &[
            (
                "createIndependentContinuation",
                function(p, "createIndependentContinuation", 1, 1, |p, a| {
                    create(p, a[0])
                })?,
            ),
            ("TERMINAL", strings(p, TERMINAL)?.freeze()?),
        ],
    )
}

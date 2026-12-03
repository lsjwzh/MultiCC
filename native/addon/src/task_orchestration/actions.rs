use super::*;
fn url<'a>(s: L<'a>, id: L<'a>, dir: L<'a>) -> Result<L<'a>> {
    let encode = s.global()?.get(c"encodeURIComponent")?;
    let first = call(
        text(s, "/air?task=")?,
        c"concat",
        &[encode.call_plain(&[id])?],
    )?;
    if dir.truthy()? {
        call(
            first,
            c"concat",
            &[text(s, "&dir=")?, encode.call_plain(&[dir])?],
        )
    } else {
        Ok(first)
    }
}
fn find_task<'a>(s: L<'a>, id: L<'a>) -> Result<L<'a>> {
    if opt(s, c"isDeletedTask", &[id])?.truthy()? {
        return Err(failure(s, "task_not_found", "Task not found", 404.)?);
    }
    let task = or!(get(s, "task", id)?, dep(s, c"getTask", &[id])?)?;
    if !task.truthy()? {
        return Err(failure(s, "task_not_found", "Task not found", 404.)?);
    }
    Ok(task)
}
fn session_ids(task: L<'_>) -> Result<L<'_>> {
    let ids = arr(
        task,
        &[task.get(c"sessionId")?, task.get(c"chatSessionId")?],
    )?;
    for r in list(empty_or(task.get(c"refs")?)?)? {
        push(ids, r.get(c"sessionId")?)?;
    }
    filter(ids, |v| v.truthy())
}
fn owner_facts(task: L<'_>) -> Result<L<'_>> {
    patch(
        pick(
            task,
            &[c"id", c"ownerShellId", c"sessionId", c"chatSessionId"],
        )?,
        &[(
            "refs",
            map(empty_or(task.get(c"refs")?)?, |r| pick(r, &[c"sessionId"]))?,
        )],
    )
}
fn access_facts(task: L<'_>) -> Result<L<'_>> {
    pick(task, &[c"taskFirst", c"origin", c"forkedFromTaskId"])
}
fn life_facts(lifecycle: L<'_>) -> Result<L<'_>> {
    if lifecycle.truthy()? {
        pick(lifecycle, &[c"status", c"deleting"])
    } else {
        Ok(lifecycle)
    }
}
fn record_facts(record: L<'_>) -> Result<L<'_>> {
    if record.truthy()? {
        pick(
            record,
            &[c"kind", c"type", c"taskExecutionSlot", c"experimentalMode"],
        )
    } else {
        Ok(record)
    }
}
pub(super) fn owner_of<'a>(s: L<'a>, task: L<'a>) -> Result<L<'a>> {
    let records = fields(s, &[])?;
    for id in list(unique(session_ids(task)?)?)? {
        records.set_key(id, record_facts(dep(s, c"getRecord", &[id])?)?)?;
    }
    let plan = rule(
        s,
        fields(
            s,
            &[
                ("action", text(s, "ownerPlan")?),
                ("task", owner_facts(task)?),
                ("records", records),
                ("taskFirst", d(s)?.get(c"ports")?.get(c"taskFirst")?),
            ],
        )?,
    )?;
    if plan.optional(c"shellId")?.truthy()? {
        dep(s, c"shell", &[plan.get(c"shellId")?])
    } else if plan.optional(c"sessionId")?.truthy()? {
        dep(s, c"open", &[plan.get(c"sessionId")?])
    } else {
        null(s)
    }
}
fn stored<'a>(s: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let store = s.get(c"store")?;
    let cached = if store.get(c"cachedById")?.truthy()? {
        call(
            call(store, c"cachedById", &[text(s, "task")?])?,
            c"get",
            &[id],
        )?
    } else {
        null(s)?
    };
    if cached.truthy()? {
        Ok(cached)
    } else {
        get(s, "task", id)
    }
}
pub(super) fn access<'a>(s: L<'a>, value: L<'a>) -> Result<L<'a>> {
    let task = if value.kind()? == sys::ValueType::napi_string {
        find_task(s, value)?
    } else if value.truthy()? {
        or!(stored(s, value.get(c"id")?)?, value)?
    } else {
        value
    };
    let owner = if task.truthy()? {
        owner_of(s, task)?
    } else {
        null(s)?
    };
    rule(
        s,
        fields(
            s,
            &[
                ("action", text(s, "taskAccess")?),
                (
                    "task",
                    if task.truthy()? {
                        access_facts(task)?
                    } else {
                        null(s)?
                    },
                ),
                (
                    "owner",
                    if owner.truthy()? {
                        pick(owner, &[c"id", c"standalone", c"sourceSessionId"])?
                    } else {
                        owner
                    },
                ),
                (
                    "lifecycle",
                    if task.truthy()? {
                        life_facts(or!(dep(s, c"getTask", &[task.get(c"id")?])?, task)?)?
                    } else {
                        null(s)?
                    },
                ),
            ],
        )?,
    )
}
fn access_batch_finish<'a>(f: L<'a>, results: L<'a>) -> Result<L<'a>> {
    let s = frame_owner(f)?;
    let out = s.global()?.get(c"Map")?.construct(&[])?;
    for (i, t) in list(f.get(c"tasks")?)?.iter().enumerate() {
        let row = results.element(i as u32)?;
        let value = if row.optional(c"pending")?.truthy()? {
            access(s, *t)?
        } else {
            row
        };
        call(out, c"set", &[t.get(c"id")?, value])?;
    }
    Ok(out)
}
fn access_batch<'a>(s: L<'a>, tasks: L<'a>, asynchronous: bool) -> Result<L<'a>> {
    let store = s.get(c"store")?;
    let by_id = if store.get(c"cachedById")?.truthy()? {
        call(store, c"cachedById", &[text(s, "task")?])?
    } else {
        null(s)?
    };
    let rows = map(tasks, |t| {
        or!(optional(by_id, c"get", &[t.get(c"id")?])?, t)
    })?;
    let records = fields(s, &[])?;
    for task in list(rows)? {
        for id in list(session_ids(task)?)? {
            if !call(s.global()?.get(c"Object")?, c"hasOwn", &[records, id])?.truthy()? {
                records.set_key(id, record_facts(dep(s, c"getRecord", &[id])?)?)?;
            }
        }
    }
    let items = map(rows, |task| {
        let facts = owner_facts(task)?;
        facts.spread_from(access_facts(task)?)?;
        fields(
            s,
            &[
                ("task", facts),
                (
                    "lifecycle",
                    life_facts(or!(dep(s, c"getTask", &[task.get(c"id")?])?, task)?)?,
                ),
            ],
        )
    })?;
    let command = fields(
        s,
        &[
            ("action", text(s, "accessBatch")?),
            ("records", records),
            ("taskFirst", d(s)?.get(c"ports")?.get(c"taskFirst")?),
            ("items", items),
        ],
    )?;
    let f = frame(s, &[("tasks", tasks)])?;
    if asynchronous {
        then(call(store, c"airAccessAsync", &[command])?, f, |f, a| {
            if a[0].truthy()? {
                access_batch_finish(f, a[0])
            } else {
                Ok(a[0])
            }
        })
    } else {
        access_batch_finish(f, rule(s, command)?)
    }
}
fn entry_finish<'a>(f: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let s = frame_owner(f)?;
    let task = f.get(c"task")?;
    let lifecycle = f.get(c"lifecycle")?;
    let access = f.get(c"access")?;
    let id = f.get(c"id")?;
    let display = fields(
        s,
        &[
            ("id", id),
            ("title", or!(lifecycle.get(c"title")?, task.get(c"title")?)?),
        ],
    )?;
    for (name, fallback) in [
        ("recordType", null(s)?),
        ("description", text(s, "")?),
        ("acceptanceCriteria", text(s, "")?),
        ("workflowStage", null(s)?),
        ("priority", null(s)?),
        ("dueAt", null(s)?),
    ] {
        put(
            display,
            name,
            or!(or!(prop(lifecycle, name)?, prop(task, name)?)?, fallback)?,
        )?;
    }
    display.set(
        c"planningRevision",
        coalesce!(
            coalesce!(
                lifecycle.get(c"planningRevision")?,
                task.get(c"planningRevision")?,
            )?,
            null(s)?,
        )?,
    )?;
    for name in [
        "assigneeEmployeeId",
        "assigneeSnapshot",
        "employeeAssignmentVersion",
    ] {
        let from_task = prop(task, name)?;
        let value = if !from_task.undefined()? {
            from_task
        } else {
            coalesce!(prop(lifecycle, name)?, null(s)?)?
        };
        put(display, name, value)?;
    }
    display.spread_from(access)?;
    let code = d(s)?.get(c"ports")?.get(c"taskShortCode")?;
    let out = fields(
        s,
        &[
            ("ok", flag(s, true)?),
            (
                "task",
                call(native(s)?, c"taskDisplayTask", &[display, code])?,
            ),
            ("messages", f.get(c"messages")?),
            ("execution", a[0]),
        ],
    )?;
    if f.get(c"messageScope")?.truthy()? {
        let ids = f.get(c"scope")?.get(c"sessionIds")?;
        out.set(
            c"messageScope",
            fields(
                s,
                &[
                    ("sessionIds", ids),
                    ("snapshotIds", f.get(c"snapshotIds")?),
                    (
                        "streaming",
                        filter(ids, |id| {
                            opt(s, c"getLiveState", &[id])?
                                .optional(c"isStreaming")?
                                .truthy()
                        })?,
                    ),
                ],
            )?,
        )?;
    }
    out.set(c"sessionId", f.get(c"sid")?)?;
    out.spread_from(access)?;
    out.set(c"url", url(s, id, task.get(c"dirId")?)?)?;
    out.set(
        c"returnUrl",
        if access.get(c"sourceSessionId")?.truthy()? {
            call(
                text(s, "/chat.html?session=")?,
                c"concat",
                &[s.global()?
                    .get(c"encodeURIComponent")?
                    .call_plain(&[access.get(c"sourceSessionId")?])?],
            )?
        } else {
            null(s)?
        },
    )?;
    Ok(out)
}
pub(super) fn entry<'a>(s: L<'a>, id: L<'a>, options: L<'a>) -> Result<L<'a>> {
    async_result(s, || {
        let task = find_task(s, id)?;
        let lifecycle = or!(dep(s, c"getTask", &[id])?, task)?;
        let access = access(s, task)?;
        let owner = if access.get(c"ownerShellId")?.truthy()? {
            dep(s, c"shell", &[access.get(c"ownerShellId")?])?
        } else {
            null(s)?
        };
        let ids = arr(
            s,
            &[
                task.get(c"sessionId")?,
                task.get(c"chatSessionId")?,
                access.get(c"sourceSessionId")?,
            ],
        )?;
        let sid = or!(
            find(ids, |id| {
                Ok(id.truthy()? && dep(s, c"getRecord", &[id])?.truthy()?)
            })?,
            null(s)?,
        )?;
        let include = with_default(options.get(c"includeMessages")?, flag(s, true)?)?.truthy()?;
        let message_scope = with_default(options.get(c"messageScope")?, flag(s, false)?)?;
        let scope = if include || message_scope.truthy()? {
            let scope = if owner.truthy()? {
                dep(s, c"chatScope", &[owner.get(c"id")?])?
            } else {
                fields(
                    s,
                    &[(
                        "sessionIds",
                        unique(map(empty_or(task.get(c"refs")?)?, |r| r.get(c"sessionId"))?)?,
                    )],
                )?
            };
            let ids = scope.get(c"sessionIds")?;
            if sid.truthy()? && !has(ids, sid)? {
                push(ids, sid)?;
            }
            for source in list(empty_or(task.get(c"historySessionIds")?)?)? {
                if !has(ids, source)? {
                    push(ids, source)?;
                }
            }
            scope
        } else {
            undef(s)?
        };
        let snapshots = if task.get(c"forkedFromTaskId")?.truthy()?
            || task.get(c"separatedFromTaskId")?.truthy()?
        {
            empty_or(task.get(c"snapshotIds")?)?
        } else {
            array(s)?
        };
        let messages = if include {
            let inherited = array(s)?;
            for snap in list(snapshots)? {
                for m in list(empty_or(get(s, "snapshot", snap)?.optional(c"messages")?)?)? {
                    push(
                        inherited,
                        patch(
                            m,
                            &[
                                ("inherited", flag(s, true)?),
                                (
                                    "content",
                                    or!(
                                        or!(m.get(c"content")?, m.get(c"evidenceExcerpt")?)?,
                                        text(s, "")?,
                                    )?,
                                ),
                            ],
                        )?,
                    )?;
                }
            }
            let live = call(
                b(s, c"taskShellPorts")?.get(c"historyContext")?,
                c"shellRecords",
                &[
                    scope,
                    d(s)?.get(c"getHistory")?,
                    d(s)?.get(c"ports")?.get(c"getLiveState")?,
                ],
            )?;
            let live = filter(live, |m| {
                Ok(m.get(c"taskId")?.equals(id)?
                    || (!m.get(c"taskId")?.truthy()? && m.get(c"sourceSessionId")?.equals(sid)?))
            })?;
            let live_ids = filter(map(live, |m| m.get(c"sourceMessageId"))?, |v| v.truthy())?;
            let inherited = filter(inherited, |m| {
                Ok(!m.get(c"sourceMessageId")?.truthy()?
                    || !has(live_ids, m.get(c"sourceMessageId")?)?)
            })?;
            let callbacks = fields(
                s,
                &[
                    (
                        "getTask",
                        function(s, "getTask", 1, 1, |s, a| {
                            or!(get(s, "task", a[0])?, dep(s, c"getTask", &[a[0]])?)
                        })?,
                    ),
                    ("codeFor", d(s)?.get(c"ports")?.get(c"taskShortCode")?),
                ],
            )?;
            call(
                native(s)?,
                c"taskDisplayMessages",
                &[call(inherited, c"concat", &[live])?, task, callbacks],
            )?
        } else {
            array(s)?
        };
        let f = frame(
            s,
            &[
                ("task", task),
                ("lifecycle", lifecycle),
                ("access", access),
                ("id", id),
                ("messages", messages),
                ("sid", sid),
                ("scope", scope),
                ("snapshotIds", snapshots),
                ("messageScope", message_scope),
            ],
        )?;
        let execution = if sid.truthy()? && dep(s, c"getRecord", &[sid])?.truthy()? {
            dep(s, c"getExecution", &[sid])?
        } else {
            fields(
                s,
                &[("busy", flag(s, false)?), ("status", text(s, "idle")?)],
            )?
        };
        then(execution, f, entry_finish)
    })
}
fn capacity<'a>(s: L<'a>, dir: L<'a>) -> Result<bool> {
    call(
        b(s, c"taskShellCapacity")?,
        c"directoryAtCapacity",
        &[s.get(c"store")?, dir],
    )?
    .truthy()
}
fn runtime_fields(record: L<'_>, extended: bool) -> Result<L<'_>> {
    let out = fields(record, &[])?;
    let mut keys = vec![
        c"cli",
        c"model",
        c"provider",
        c"providerSelection",
        c"effort",
        c"claudeWorkflow",
        c"preferSubtasks",
        c"agent",
    ];
    if extended {
        keys.extend([c"subagent", c"rolePrompt", c"rolePresetId"]);
    }
    for k in keys {
        let v = record.optional(k)?;
        if !v.undefined()? {
            out.set(k, v)?;
        }
    }
    Ok(out)
}
fn shell_row<'a>(s: L<'a>, task: L<'a>) -> Result<L<'a>> {
    fields(
        s,
        &[
            ("id", task.get(c"ownerShellId")?),
            ("sourceSessionId", task.get(c"sessionId")?),
            ("dirId", task.get(c"dirId")?),
            ("standalone", flag(s, true)?),
            ("currentTaskId", task.get(c"id")?),
            ("defaultTaskId", task.get(c"id")?),
            ("cursorVersion", num(s, 0.)?),
            ("createdAt", task.get(c"createdAt")?),
        ],
    )
}
fn save_identity<'a>(s: L<'a>, task: L<'a>) -> Result<()> {
    set(s, "task", task.get(c"id")?, task)?;
    set(s, "shell", task.get(c"ownerShellId")?, shell_row(s, task)?)?;
    set(
        s,
        "link",
        key_pair(task.get(c"ownerShellId")?, task.get(c"id")?)?,
        fields(
            s,
            &[
                ("shellId", task.get(c"ownerShellId")?),
                ("taskId", task.get(c"id")?),
            ],
        )?,
    )?;
    Ok(())
}
fn finish_index<'a>(f: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let s = frame_owner(f)?;
    let task = f.get(c"task")?;
    if !a[0].optional(c"ok")?.truthy()? {
        return Err(fail(s, "task_index_failed")?);
    }
    if f.get(c"kind")?.is_string("bind")? {
        task.delete(c"bindingPending")?;
        set(s, "task", task.get(c"id")?, task)?;
        return undef(s);
    }
    let receipt = f.get(c"receipt")?;
    if f.get(c"kind")?.is_string("fork")? {
        receipt.set(c"status", text(s, "ready")?)?;
    }
    let result = fields(
        s,
        &[
            ("ok", flag(s, true)?),
            ("taskId", task.get(c"id")?),
            ("sessionId", task.get(c"sessionId")?),
            ("shellId", task.get(c"ownerShellId")?),
            ("url", url(s, task.get(c"id")?, task.get(c"dirId")?)?),
        ],
    )?;
    receipt.set(c"result", result)?;
    set(
        s,
        if f.get(c"kind")?.is_string("fork")? {
            "fork"
        } else {
            "task-create"
        },
        f.get(c"key")?,
        receipt,
    )?;
    Ok(result)
}
fn finish_execution<'a>(f: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let s = frame_owner(f)?;
    let task = f.get(c"task")?;
    if !f.get(c"skipCreate")?.truthy()? {
        let created = a[0];
        if !created.optional(c"ok")?.truthy()? {
            let code = fold_string(or!(
                created.optional(c"code")?,
                text(s, "execution_create_failed")?,
            )?)?;
            if f.get(c"kind")?.is_string("create")? {
                return Err(failure(
                    s,
                    &code,
                    &fold_string(or!(
                        created.optional(c"error")?,
                        text(s, "Invalid AI configuration")?,
                    )?)?,
                    400.,
                )?);
            }
            return Err(fail(s, &code)?);
        }
        task.set(c"ready", flag(s, true)?)?;
        task.set(c"baseline", created.get(c"baseline")?)?;
        set(s, "task", task.get(c"id")?, task)?;
    }
    then(dep(s, c"indexTask", &[task])?, f, finish_index)
}
fn materialize(f: L<'_>) -> Result<L<'_>> {
    let s = frame_owner(f)?;
    let task = f.get(c"task")?;
    let ready = task.get(c"ready")?.truthy()?;
    f.set(c"skipCreate", flag(s, ready)?)?;
    let pending = async_result(s, || {
        if ready {
            finish_execution(f, &mut [undef(s)?])
        } else {
            then(
                dep(s, c"createExecution", &[task, task.get(c"runtime")?])?,
                f,
                finish_execution,
            )
        }
    })?;
    if f.get(c"kind")?.is_string("fork")? {
        recover(pending, f, |f, a| {
            let s = frame_owner(f)?;
            let receipt = f.get(c"receipt")?;
            receipt.set(c"status", text(s, "failed")?)?;
            receipt.set(c"code", or!(a[0].get(c"code")?, text(s, "fork_failed")?)?)?;
            set(s, "fork", f.get(c"key")?, receipt)?;
            Err(a[0].throw_error())
        })
    } else {
        Ok(pending)
    }
}
fn bind<'a>(s: L<'a>, id: L<'a>, options: L<'a>) -> Result<L<'a>> {
    async_result(s, || {
        let existing = get(s, "task", id)?;
        let indexed = find_task(s, id)?;
        let lifecycle = or!(dep(s, c"getTask", &[id])?, indexed)?;
        if (existing.optional(c"embedded")?.is_true()? && !existing.get(c"ready")?.truthy()?)
            || (existing.optional(c"ready")?.truthy()?
                && !existing.get(c"bindingPending")?.truthy()?)
            || lifecycle.get(c"status")?.is_string("archived")?
            || lifecycle.get(c"deleting")?.truthy()?
            || (!existing.truthy()? && indexed.get(c"chatSessionId")?.truthy()?)
        {
            return entry(s, id, options);
        }
        let dir = or!(
            or!(
                existing.optional(c"dirId")?,
                opt(s, c"taskDirectory", &[indexed])?,
            )?,
            indexed.get(c"dirId")?,
        )?;
        if !dir.truthy()? || !opt(s, c"getDirectory", &[dir])?.truthy()? {
            return entry(s, id, options);
        }
        let key = call(text(s, "task-bind:")?, c"concat", &[id])?;
        let pending = call(s.get(c"flights")?, c"get", &[key])?;
        let f = frame(
            s,
            &[
                ("kind", text(s, "bind")?),
                ("key", key),
                ("id", id),
                ("options", options),
                ("indexed", indexed),
                ("dir", dir),
            ],
        )?;
        if pending.truthy()? {
            return then(pending, f, |f, _| {
                entry(frame_owner(f)?, f.get(c"id")?, f.get(c"options")?)
            });
        }
        let pending = async_result(s, || {
            let task = get(s, "task", id)?;
            if task.truthy()? {
                f.set(c"task", task)?;
                return materialize(f);
            }
            then(entry(s, id, fields(s, &[])?)?, f, |f, a| {
                let s = frame_owner(f)?;
                let id = f.get(c"id")?;
                let indexed = f.get(c"indexed")?;
                let snapshot = call(
                    b(s, c"taskShellPorts")?.get(c"historyContext")?,
                    c"historySnapshot",
                    &[id, a[0].get(c"messages")?],
                )?;
                let suffix = call(
                    id,
                    c"replace",
                    &[
                        s.global()?
                            .get(c"RegExp")?
                            .construct(&[text(s, "^tsk_")?])?,
                        text(s, "")?,
                    ],
                )?;
                let sid = call(text(s, "task-")?, c"concat", &[suffix])?;
                let shell = id_hash(s, "sh_", sid, 24.)?;
                if dep(s, c"getRecord", &[sid])?.truthy()? {
                    return Err(fail(s, "task_identity_mismatch")?);
                }
                let task = fields(
                    s,
                    &[
                        ("id", id),
                        ("dirId", f.get(c"dir")?),
                        ("title", or!(indexed.get(c"title")?, id)?),
                        ("sessionId", sid),
                        ("ownerShellId", shell),
                        ("taskFirst", flag(s, true)?),
                        ("ready", flag(s, false)?),
                        ("bindingPending", flag(s, true)?),
                        ("createdAt", or!(indexed.get(c"createdAt")?, clock(s)?)?),
                        (
                            "historySessionIds",
                            unique(map(empty_or(indexed.get(c"refs")?)?, |r| {
                                r.get(c"sessionId")
                            })?)?,
                        ),
                        (
                            "snapshotIds",
                            if length(snapshot.get(c"messages")?)? > 0 {
                                arr(s, &[snapshot.get(c"hash")?])?
                            } else {
                                array(s)?
                            },
                        ),
                        (
                            "runtime",
                            or!(
                                opt(s, c"defaultTaskRuntime", &[indexed])?,
                                fields(s, &[("cli", text(s, "claude")?)])?,
                            )?,
                        ),
                    ],
                )?;
                f.set(c"task", task)?;
                f.set(c"snapshot", snapshot)?;
                transaction(s, f, |f, _| {
                    let s = frame_owner(f)?;
                    let snapshot = f.get(c"snapshot")?;
                    if length(snapshot.get(c"messages")?)? > 0 {
                        set(s, "snapshot", snapshot.get(c"hash")?, snapshot)?;
                    }
                    save_identity(s, f.get(c"task")?)?;
                    undef(s)
                })?;
                materialize(f)
            })
        })?;
        then(flight(s, key, pending)?, f, |f, _| {
            entry(frame_owner(f)?, f.get(c"id")?, f.get(c"options")?)
        })
    })
}
fn fork_record<'a>(f: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let s = frame_owner(f)?;
    let owner = f.get(c"shell")?;
    let source = f.get(c"source")?;
    let captured = f.get(c"captured")?;
    let baseline = spread(captured)?;
    baseline.delete(c"history")?;
    let snapshot = or!(
        captured.get(c"history")?,
        call(
            b(s, c"taskShellPorts")?.get(c"historyContext")?,
            c"historySnapshot",
            &[f.get(c"id")?, f.get(c"entry")?.get(c"messages")?],
        )?,
    )?;
    let task_id = id_hash(s, "tsk_", f.get(c"key")?, 32.)?;
    let sid = call(text(s, "task-")?, c"concat", &[slice(task_id, 4., None)?])?;
    let shell = id_hash(s, "sh_", sid, 24.)?;
    let records = map(
        arr(
            s,
            &[
                source.get(c"sessionId")?,
                source.get(c"chatSessionId")?,
                owner.get(c"sourceSessionId")?,
            ],
        )?,
        |id| dep(s, c"getRecord", &[id]),
    )?;
    let record = find(records, |r| r.truthy())?;
    let task = fields(
        s,
        &[
            ("id", task_id),
            ("dirId", owner.get(c"dirId")?),
            ("sessionId", sid),
            ("ownerShellId", shell),
            ("taskFirst", flag(s, true)?),
            ("title", or!(source.get(c"title")?, f.get(c"id")?)?),
            ("forkedFromTaskId", f.get(c"id")?),
            ("parentTaskId", f.get(c"id")?),
            ("ready", flag(s, false)?),
            ("createdAt", clock(s)?),
            ("snapshotIds", arr(s, &[snapshot.get(c"hash")?])?),
            ("forkBaseline", baseline),
            ("runtime", runtime_fields(record, false)?),
        ],
    )?;
    if f.get(c"input")?.get(c"assigneeEmployeeId")?.kind()? != sys::ValueType::napi_null {
        if source.optional(c"assigneeEmployeeId")?.truthy()? {
            inherit_employee(task, source)?;
        } else if source.get(c"assigneeEmployeeId")?.undefined()?
            && record
                .optional(c"taskBoundTaskId")?
                .equals(source.get(c"id")?)?
            && record.optional(c"assigneeEmployeeId")?.truthy()?
        {
            inherit_employee(task, record)?;
        }
    }
    f.set(c"task", task)?;
    f.set(c"snapshot", snapshot)?;
    transaction(s, f, |f, _| {
        let s = frame_owner(f)?;
        let task = f.get(c"task")?;
        if capacity(s, task.get(c"dirId")?)? {
            return Err(fail(s, "task_shell_task_limit")?);
        }
        let snap = f.get(c"snapshot")?;
        set(s, "snapshot", snap.get(c"hash")?, snap)?;
        save_identity(s, task)?;
        if task.optional(c"assigneeEmployeeId")?.truthy()?
            || get(s, "task-role:binding", f.get(c"id")?)?.truthy()?
        {
            optional(
                d(s)?.get(c"roles")?,
                c"inherit",
                &[f.get(c"id")?, task.get(c"id")?],
            )?;
        }
        let receipt = fields(
            s,
            &[
                ("id", f.get(c"key")?),
                ("taskId", task.get(c"id")?),
                ("sourceTaskId", f.get(c"id")?),
                ("fingerprint", f.get(c"fingerprint")?),
                ("status", text(s, "creating")?),
            ],
        )?;
        set(s, "fork", f.get(c"key")?, receipt)?;
        f.set(c"receipt", receipt)?;
        undef(s)
    })?;
    materialize(f)
}
fn fork<'a>(s: L<'a>, id: L<'a>, input: L<'a>) -> Result<L<'a>> {
    async_result(s, || {
        if opt(s, c"isTaskLifecycleBusy", &[id])?.truthy()? {
            return Err(fail(s, "task_busy")?);
        }
        if dep(s, c"getTask", &[id])?
            .optional(c"status")?
            .is_string("archived")?
            || dep(s, c"getTask", &[id])?.optional(c"deleting")?.truthy()?
        {
            return Err(fail(s, "task_archived")?);
        }
        let client = input.get(c"clientMsgId")?;
        if !valid_id(client)? {
            return Err(failure(s, "invalid_input", "clientMsgId required", 400.)?);
        }
        let key = id_hash(s, "fork_", arr(s, &[id, client])?, 40.)?;
        let selection = if input.get(c"assigneeEmployeeId")?.kind()? == sys::ValueType::napi_null {
            "free"
        } else {
            "inherit"
        };
        let fingerprint = hash(s, arr(s, &[id, text(s, selection)?])?)?;
        let pending = call(s.get(c"flights")?, c"get", &[key])?;
        if pending.truthy()? {
            return then(
                pending,
                frame(s, &[("id", id), ("input", input)])?,
                |f, _| fork(frame_owner(f)?, f.get(c"id")?, f.get(c"input")?),
            );
        }
        let run = async_result(s, || {
            let receipt = get(s, "fork", key)?;
            if receipt.optional(c"fingerprint")?.truthy()?
                && !receipt.get(c"fingerprint")?.equals(fingerprint)?
            {
                return Err(fail(s, "idempotency_conflict")?);
            }
            if receipt.optional(c"result")?.truthy()? {
                return receipt.get(c"result");
            }
            let source = find_task(s, id)?;
            let owner = owner_of(s, source)?;
            if !owner.truthy()? {
                return Err(fail(s, "source_session_missing")?);
            }
            let task = if receipt.truthy()? {
                get(s, "task", receipt.get(c"taskId")?)?
            } else {
                null(s)?
            };
            let f = frame(
                s,
                &[
                    ("kind", text(s, "fork")?),
                    ("id", id),
                    ("key", key),
                    ("fingerprint", fingerprint),
                    ("receipt", receipt),
                    ("task", task),
                    ("source", source),
                    ("shell", owner),
                    ("input", input),
                ],
            )?;
            if task.truthy()? {
                return materialize(f);
            }
            then(entry(s, id, fields(s, &[])?)?, f, |f, a| {
                let s = frame_owner(f)?;
                let source_entry = a[0];
                f.set(c"entry", source_entry)?;
                if !source_entry.get(c"execution")?.get(c"busy")?.is_false()? {
                    return Err(failure(
                        s,
                        "fork_source_busy",
                        "Wait for the source task to finish before forking",
                        409.,
                    )?);
                }
                if !d(s)?.get(c"ports")?.get(c"captureForkBaseline")?.truthy()? {
                    return Err(fail(s, "fork_unavailable")?);
                }
                let history = function(f, "history", 0, 0, |f, _| {
                    then(
                        entry(frame_owner(f)?, f.get(c"id")?, fields(f, &[])?)?,
                        f,
                        |f, a| {
                            call(
                                b(frame_owner(f)?, c"taskShellPorts")?.get(c"historyContext")?,
                                c"historySnapshot",
                                &[f.get(c"id")?, a[0].get(c"messages")?],
                            )
                        },
                    )
                })?;
                then(
                    port(
                        s,
                        c"captureForkBaseline",
                        &[f.get(c"source")?, f.get(c"shell")?, history],
                    )?,
                    f,
                    |f, a| {
                        let s = frame_owner(f)?;
                        f.set(c"captured", a[0])?;
                        let dir = f.get(c"shell")?.get(c"dirId")?;
                        if capacity(s, dir)? {
                            then(
                                port(
                                    s,
                                    c"ensureTaskSlot",
                                    &[dir, arr(s, &[f.get(c"source")?.get(c"id")?])?],
                                )?,
                                f,
                                fork_record,
                            )
                        } else {
                            fork_record(f, &mut [])
                        }
                    },
                )
            })
        })?;
        flight(s, key, run)
    })
}
fn create_record<'a>(f: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let s = frame_owner(f)?;
    let input = f.get(c"input")?;
    if !f.get(c"task")?.truthy()? {
        transaction(s, f, |f, _| {
            let s = frame_owner(f)?;
            let input = f.get(c"input")?;
            let dir = input.get(c"dirId")?;
            if capacity(s, dir)? {
                return Err(fail(s, "task_shell_task_limit")?);
            }
            let id = id_hash(s, "tsk_", f.get(c"key")?, 32.)?;
            let sid = call(text(s, "task-")?, c"concat", &[slice(id, 4., None)?])?;
            let shell = id_hash(s, "sh_", sid, 24.)?;
            let task = fields(
                s,
                &[
                    ("id", id),
                    ("dirId", dir),
                    ("title", call(input.get(c"title")?, c"trim", &[])?),
                    ("sessionId", sid),
                    ("ownerShellId", shell),
                    ("taskFirst", flag(s, true)?),
                    ("snapshotIds", array(s)?),
                    ("ready", flag(s, false)?),
                    ("createdAt", clock(s)?),
                    ("runtime", f.get(c"runtime")?),
                ],
            )?;
            let employee = f.get(c"employeeId")?;
            if employee.truthy()? {
                let bundle = f.get(c"employeeBundle")?;
                task.set(c"assigneeEmployeeId", employee)?;
                task.set(c"assigneeSnapshot", bundle.get(c"snapshot")?)?;
                task.set(c"employeeRoleBinding", bundle.get(c"employeeRoleBinding")?)?;
            }
            save_identity(s, task)?;
            f.set(c"task", task)?;
            let receipt = fields(
                s,
                &[("taskId", id), ("fingerprint", f.get(c"fingerprint")?)],
            )?;
            set(s, "task-create", f.get(c"key")?, receipt)?;
            f.set(c"receipt", receipt)?;
            undef(s)
        })?;
    }
    let _ = input;
    materialize(f)
}
fn standalone<'a>(s: L<'a>, input: L<'a>) -> Result<L<'a>> {
    async_result(s, || {
        if !valid_id(input.get(c"clientMsgId")?)?
            || input.get(c"dirId")?.kind()? != sys::ValueType::napi_string
            || !opt(s, c"getDirectory", &[input.get(c"dirId")?])?.truthy()?
            || input.get(c"title")?.kind()? != sys::ValueType::napi_string
            || !call(input.get(c"title")?, c"trim", &[])?.truthy()?
            || length(input.get(c"title")?)? > 120
        {
            return Err(failure(
                s,
                "invalid_input",
                "Directory, title and clientMsgId required",
                400.,
            )?);
        }
        let raw_runtime = runtime_fields(input, true)?;
        let raw_employee = input.get(c"assigneeEmployeeId")?;
        let employee = if raw_employee.kind()? == sys::ValueType::napi_string {
            let value = call(raw_employee, c"trim", &[])?;
            if value.truthy()? {
                value
            } else {
                null(s)?
            }
        } else {
            null(s)?
        };
        if !employee.truthy()? {
            return standalone_free(s, input, raw_runtime);
        }
        let key = id_hash(
            s,
            "create_",
            arr(s, &[input.get(c"dirId")?, input.get(c"clientMsgId")?])?,
            40.,
        )?;
        let title = call(input.get(c"title")?, c"trim", &[])?;
        let fingerprint = hash(s, arr(s, &[title, raw_runtime, employee])?)?;
        let f = frame(
            s,
            &[
                ("input", input),
                ("inputRuntime", raw_runtime),
                ("employeeId", employee),
                ("key", key),
                ("fingerprint", fingerprint),
                ("kind", text(s, "create")?),
            ],
        )?;
        let pending = call(s.get(c"flights")?, c"get", &[key])?;
        if pending.truthy()? {
            return then(pending, f, |f, _| {
                standalone(frame_owner(f)?, f.get(c"input")?)
            });
        }
        let run = async_result(s, || {
            let receipt = get(s, "task-create", key)?;
            if receipt.truthy()? && !receipt.get(c"fingerprint")?.equals(fingerprint)? {
                return Err(fail(s, "idempotency_conflict")?);
            }
            if receipt.optional(c"result")?.truthy()? {
                return receipt.get(c"result");
            }
            let task = if receipt.truthy()? {
                get(s, "task", receipt.get(c"taskId")?)?
            } else {
                null(s)?
            };
            f.set(c"task", task)?;
            f.set(c"receipt", receipt)?;
            if task.truthy()? {
                return materialize(f);
            }
            let store = b(s, c"employeeStore")?;
            then(
                call(store, c"taskDefaultsAsync", &[employee, raw_runtime])?,
                f,
                standalone_defaults,
            )
        })?;
        flight(s, key, run)
    })
}

// Preserve the existing free-task validation and replay order unchanged.
fn standalone_free<'a>(s: L<'a>, input: L<'a>, runtime: L<'a>) -> Result<L<'a>> {
    if !runtime.get(c"cli")?.truthy()? {
        runtime.set(c"cli", text(s, "claude")?)?;
    }
    then(
        opt(s, c"validateTaskRuntime", &[input.get(c"dirId")?, runtime])?,
        frame(
            s,
            &[
                ("input", input),
                ("runtime", runtime),
                ("kind", text(s, "create")?),
            ],
        )?,
        |f, a| {
            let s = frame_owner(f)?;
            let input = f.get(c"input")?;
            let runtime = f.get(c"runtime")?;
            if a[0].optional(c"ok")?.is_false()? {
                return Err(failure(
                    s,
                    "invalid_configuration",
                    &fold_string(or!(
                        a[0].get(c"error")?,
                        text(s, "Invalid AI configuration")?,
                    )?)?,
                    400.,
                )?);
            }
            let key = id_hash(
                s,
                "create_",
                arr(s, &[input.get(c"dirId")?, input.get(c"clientMsgId")?])?,
                40.,
            )?;
            let fingerprint = hash(
                s,
                arr(s, &[call(input.get(c"title")?, c"trim", &[])?, runtime])?,
            )?;
            let pending = call(s.get(c"flights")?, c"get", &[key])?;
            if pending.truthy()? {
                return then(pending, f, |f, _| {
                    standalone(frame_owner(f)?, f.get(c"input")?)
                });
            }
            f.set(c"key", key)?;
            f.set(c"fingerprint", fingerprint)?;
            let run = async_result(s, || {
                let receipt = get(s, "task-create", key)?;
                if receipt.truthy()? && !receipt.get(c"fingerprint")?.equals(fingerprint)? {
                    return Err(fail(s, "idempotency_conflict")?);
                }
                if receipt.optional(c"result")?.truthy()? {
                    return receipt.get(c"result");
                }
                let task = if receipt.truthy()? {
                    get(s, "task", receipt.get(c"taskId")?)?
                } else {
                    null(s)?
                };
                f.set(c"task", task)?;
                f.set(c"receipt", receipt)?;
                if !task.truthy()? && capacity(s, input.get(c"dirId")?)? {
                    then(
                        port(s, c"ensureTaskSlot", &[input.get(c"dirId")?])?,
                        f,
                        create_record,
                    )
                } else {
                    create_record(f, &mut [])
                }
            })?;
            flight(s, key, run)
        },
    )
}

fn standalone_defaults<'a>(f: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let s = frame_owner(f)?;
    let input = f.get(c"input")?;
    let employee = f.get(c"employeeId")?;
    let bundle = a[0];
    if employee.truthy()? && bundle.optional(c"ok")?.is_false()? {
        let code = fold_string(or!(bundle.optional(c"code")?, text(s, "employee_error")?)?)?;
        let message = fold_string(or!(bundle.optional(c"error")?, text(s, &code)?)?)?;
        let status = bundle.optional(c"status")?.explicit_number()?;
        return Err(failure(
            s,
            &code,
            &message,
            if status.is_finite() { status } else { 400. },
        )?);
    }
    let runtime = if employee.truthy()? {
        bundle.get(c"runtime")?
    } else {
        f.get(c"inputRuntime")?
    };
    if !runtime.get(c"cli")?.truthy()? {
        runtime.set(c"cli", text(s, "claude")?)?;
    }
    f.set(c"runtime", runtime)?;
    f.set(c"employeeBundle", bundle)?;
    then(
        opt(s, c"validateTaskRuntime", &[input.get(c"dirId")?, runtime])?,
        f,
        |f, a| {
            let s = frame_owner(f)?;
            let input = f.get(c"input")?;
            let runtime = f.get(c"runtime")?;
            if a[0].optional(c"ok")?.is_false()? {
                return Err(failure(
                    s,
                    "invalid_configuration",
                    &fold_string(or!(
                        a[0].get(c"error")?,
                        text(s, "Invalid AI configuration")?,
                    )?)?,
                    400.,
                )?);
            }
            let _ = runtime;
            if capacity(s, input.get(c"dirId")?)? {
                then(
                    port(s, c"ensureTaskSlot", &[input.get(c"dirId")?])?,
                    f,
                    create_record,
                )
            } else {
                create_record(f, &mut [])
            }
        },
    )
}

fn employee_same(a: L<'_>, b: L<'_>) -> Result<bool> {
    let a_str = if a.kind()? == sys::ValueType::napi_string {
        Some(fold_string(a)?)
    } else {
        None
    };
    let b_str = if b.kind()? == sys::ValueType::napi_string {
        Some(fold_string(b)?)
    } else {
        None
    };
    Ok(a_str == b_str)
}

fn sync_employee_projections<'a>(
    s: L<'a>,
    task: L<'a>,
    sid: L<'a>,
    record: L<'a>,
) -> Result<L<'a>> {
    let emp_id = or!(task.get(c"assigneeEmployeeId")?, null(s)?)?;
    let snapshot = or!(task.get(c"assigneeSnapshot")?, null(s)?)?;
    let version = coalesce!(task.get(c"employeeAssignmentVersion")?, num(s, 0.)?)?;
    if d(s)?
        .get(c"ports")?
        .optional(c"syncSessionEmployee")?
        .truthy()?
    {
        opt(s, c"syncSessionEmployee", &[sid, emp_id, snapshot, version])?;
    } else {
        record.set(c"assigneeEmployeeId", emp_id)?;
        record.set(c"assigneeSnapshot", snapshot)?;
        record.set(c"employeeAssignmentVersion", version)?;
    }
    let indexed = dep(s, c"indexTask", &[task])?;
    if indexed.optional(c"ok")?.is_false()? {
        return Err(fail(s, "task_index_failed")?);
    }
    Ok(indexed)
}

fn finish_assign_employee<'a>(f: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let s = frame_owner(f)?;
    let id = f.get(c"id")?;
    let sid = f.get(c"sid")?;
    if opt(s, c"isTaskLifecycleBusy", &[id])?.truthy()?
        || opt(s, c"hasBackground", &[sid])?.truthy()?
        || opt(s, c"isWorkspaceBusy", &[sid])?.truthy()?
        || opt(s, c"getLiveState", &[sid])?
            .optional(c"isStreaming")?
            .truthy()?
    {
        return Err(failure(
            s,
            "task_busy",
            "任务正在运行中，请等待本轮结束后再切换虚拟员工",
            409.,
        )?);
    }
    let task = get(s, "task", id)?;
    let record = dep(s, c"getRecord", &[sid])?;
    if !task.truthy()? || !record.truthy()? {
        return Err(failure(s, "task_not_found", "Task not found", 404.)?);
    }
    let target = f.get(c"employeeId")?;
    let input = f.get(c"input")?;
    let bundle = a[0];
    if target.truthy()? && bundle.optional(c"ok")?.is_false()? {
        let code = fold_string(or!(bundle.optional(c"code")?, text(s, "employee_error")?)?)?;
        let message = fold_string(or!(bundle.optional(c"error")?, text(s, &code)?)?)?;
        let status = bundle.optional(c"status")?.explicit_number()?;
        return Err(failure(
            s,
            &code,
            &message,
            if status.is_finite() { status } else { 400. },
        )?);
    }
    let current_version = task.get(c"employeeAssignmentVersion")?;
    let expected = input.get(c"expectedVersion")?;
    let version_ok = if expected.nullish()? {
        true
    } else {
        let cur = if current_version.nullish()? {
            0.
        } else {
            current_version.explicit_number()?
        };
        expected.explicit_number()? == cur
    };
    let board_task = dep(s, c"getTask", &[id])?;
    if version_ok && employee_same(task.get(c"assigneeEmployeeId")?, target)? {
        let record_matches = employee_same(record.get(c"assigneeEmployeeId")?, target)?;
        let board_matches =
            !board_task.truthy()? || employee_same(board_task.get(c"assigneeEmployeeId")?, target)?;
        if !record_matches || !board_matches {
            sync_employee_projections(s, task, sid, record)?;
        }
        let roles = optional(d(s)?.get(c"roles")?, c"current", &[id])?;
        return fields(
            s,
            &[
                ("ok", flag(s, true)?),
                ("taskId", id),
                ("sessionId", sid),
                (
                    "assigneeEmployeeId",
                    or!(task.get(c"assigneeEmployeeId")?, null(s)?)?,
                ),
                (
                    "assigneeSnapshot",
                    or!(task.get(c"assigneeSnapshot")?, null(s)?)?,
                ),
                (
                    "employeeAssignmentVersion",
                    coalesce!(current_version, num(s, 0.)?)?,
                ),
                ("roleBindings", or!(roles, null(s)?)?),
                ("unchanged", flag(s, record_matches && board_matches)?),
            ],
        );
    }
    let rule_input = fields(
        s,
        &[
            ("assigneeEmployeeId", target),
            (
                "assigneeSnapshot",
                if target.truthy()? {
                    or!(bundle.get(c"snapshot")?, null(s)?)?
                } else {
                    null(s)?
                },
            ),
            (
                "employeeRoleBinding",
                if target.truthy()? {
                    or!(bundle.get(c"employeeRoleBinding")?, null(s)?)?
                } else {
                    null(s)?
                },
            ),
            (
                "expectedVersion",
                if expected.undefined()? {
                    null(s)?
                } else {
                    expected
                },
            ),
        ],
    )?;
    let result = rule(
        s,
        fields(
            s,
            &[
                ("action", text(s, "assignEmployee")?),
                ("taskId", id),
                ("record", record),
                (
                    "directory",
                    opt(s, c"getDirectory", &[task.get(c"dirId")?])?,
                ),
                ("now", clock(s)?),
                ("input", rule_input),
            ],
        )?,
    )?;
    let updated_task = result.get(c"task")?;
    sync_employee_projections(s, updated_task, sid, record)?;
    fields(
        s,
        &[
            ("ok", flag(s, true)?),
            ("taskId", id),
            ("sessionId", sid),
            (
                "assigneeEmployeeId",
                or!(updated_task.get(c"assigneeEmployeeId")?, null(s)?)?,
            ),
            (
                "assigneeSnapshot",
                or!(updated_task.get(c"assigneeSnapshot")?, null(s)?)?,
            ),
            (
                "employeeAssignmentVersion",
                result.get(c"employeeAssignmentVersion")?,
            ),
            ("roleBindings", result.get(c"roleBindings")?),
            ("unchanged", flag(s, false)?),
        ],
    )
}

fn assign_employee<'a>(s: L<'a>, id: L<'a>, input: L<'a>) -> Result<L<'a>> {
    async_result(s, || {
        if id.kind()? != sys::ValueType::napi_string || !call(id, c"trim", &[])?.truthy()? {
            return Err(failure(s, "invalid_input", "taskId required", 400.)?);
        }
        let raw_employee = input.get(c"assigneeEmployeeId")?;
        let target = if raw_employee.nullish()? {
            null(s)?
        } else if raw_employee.kind()? == sys::ValueType::napi_string {
            let trimmed = call(raw_employee, c"trim", &[])?;
            if trimmed.truthy()? {
                trimmed
            } else {
                null(s)?
            }
        } else {
            return Err(failure(
                s,
                "invalid_employee_input",
                "assigneeEmployeeId must be a string or null",
                400.,
            )?);
        };
        let task = get(s, "task", id)?;
        if !task.truthy()? {
            return Err(failure(s, "task_not_found", "Task not found", 404.)?);
        }
        if access(s, task)?.get(c"readOnly")?.truthy()? {
            return Err(failure(
                s,
                "task_board_read_only",
                "Return to the original conversation or fork an independent task",
                409.,
            )?);
        }
        let sid = task.get(c"sessionId")?;
        let record = if sid.truthy()? {
            dep(s, c"getRecord", &[sid])?
        } else {
            null(s)?
        };
        if !task.get(c"taskFirst")?.is_true()?
            || !sid.truthy()?
            || !record.truthy()?
            || !record.get(c"taskBoundTaskId")?.equals(id)?
        {
            return Err(failure(
                s,
                "employee_assignment_session_mismatch",
                "仅独立任务支持关联虚拟员工",
                409.,
            )?);
        }
        if opt(s, c"isTaskLifecycleBusy", &[id])?.truthy()?
            || opt(s, c"hasBackground", &[sid])?.truthy()?
            || opt(s, c"isWorkspaceBusy", &[sid])?.truthy()?
            || opt(s, c"getLiveState", &[sid])?
                .optional(c"isStreaming")?
                .truthy()?
        {
            return Err(failure(
                s,
                "task_busy",
                "任务正在运行中，请等待本轮结束后再切换虚拟员工",
                409.,
            )?);
        }
        let f = frame(
            s,
            &[
                ("id", id),
                ("sid", sid),
                ("task", task),
                ("record", record),
                ("employeeId", target),
                ("input", input),
            ],
        )?;
        then(dep(s, c"getExecution", &[sid])?, f, |f, a| {
            let s = frame_owner(f)?;
            if !a[0].optional(c"busy")?.is_false()? {
                return Err(failure(
                    s,
                    "task_busy",
                    "任务正在运行中，请等待本轮结束后再切换虚拟员工",
                    409.,
                )?);
            }
            let target = f.get(c"employeeId")?;
            if target.truthy()? {
                let store = b(s, c"employeeStore")?;
                then(
                    call(store, c"taskDefaultsAsync", &[target, fields(s, &[])?])?,
                    f,
                    finish_assign_employee,
                )
            } else {
                finish_assign_employee(f, &mut [null(s)?])
            }
        })
    })
}
pub(super) fn create<'a>(p: L<'a>, deps: L<'a>) -> Result<L<'a>> {
    let deps = capture(
        deps,
        &[
            c"store",
            c"getRecord",
            c"getTask",
            c"getHistory",
            c"getExecution",
            c"createExecution",
            c"indexTask",
            c"ports",
            c"shell",
            c"open",
            c"chatScope",
            c"roles",
        ],
    )?;
    let s = state(p, deps)?;
    defaulted_methods(
        s,
        &[
            ("ownerOf", 1, 1, |s, a| owner_of(s, a[0])),
            ("taskEntry", 1, 2, |s, a| {
                entry(s, a[0], default_object(a[1])?)
            }),
            ("bindPlannedTask", 1, 2, |s, a| {
                bind(s, a[0], default_object(a[1])?)
            }),
            ("taskAccess", 1, 1, |s, a| access(s, a[0])),
            ("taskAccessBatch", 1, 2, |s, a| {
                access_batch(s, a[0], with_default(a[1], flag(s, false)?)?.truthy()?)
            }),
            ("taskAccessBatchAsync", 1, 1, |s, a| {
                access_batch(s, a[0], true)
            }),
            ("assertBoardWritable", 1, 1, |s, a| {
                if access(s, a[0])?.get(c"readOnly")?.truthy()? {
                    return Err(failure(
                        s,
                        "task_board_read_only",
                        "Return to the original conversation or fork an independent task",
                        409.,
                    )?);
                }
                undef(s)
            }),
            ("forkTask", 1, 2, |s, a| {
                fork(s, a[0], default_object(a[1])?)
            }),
            ("createStandalone", 0, 1, |s, a| {
                standalone(s, default_object(a[0])?)
            }),
            ("assignEmployee", 1, 2, |s, a| {
                assign_employee(s, a[0], default_object(a[1])?)
            }),
        ],
    )
}
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    methods(p, &[("createTaskActions", 1, |p, a| create(p, a[0]))])
}

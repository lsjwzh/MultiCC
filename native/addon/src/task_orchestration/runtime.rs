use super::*;

// Captured callbacks use super::dep; live member ports retain their receiver.
fn d(s: L<'_>) -> Result<L<'_>> {
    s.get(c"runtimePorts")
}
fn error_clean(e: L<'_>) -> Result<L<'_>> {
    let code = slice(
        string(or!(e.optional(c"code")?, text(e, "task_shell_failed")?)?)?,
        0.,
        Some(100.),
    )?;
    let mut message = string(or!(e.optional(c"message")?, e)?)?;
    for (pattern, replacement) in [
        ("(Bearer\\s+)[^\\s]+", "$1[redacted]"),
        (
            "((?:token|api[_-]?key|password|secret)\\s*[=:]\\s*)[^\\s,;]+",
            "$1[redacted]",
        ),
    ] {
        let re = e
            .global()?
            .get(c"RegExp")?
            .construct(&[text(e, pattern)?, text(e, "gi")?])?;
        message = call(message, c"replace", &[re, text(e, replacement)?])?;
    }
    fields(
        e,
        &[
            ("code", code),
            ("message", slice(message, 0., Some(4000.))?),
        ],
    )
}
fn identifier<'a>(v: L<'a>, name: &str) -> Result<L<'a>> {
    if !valid_id(v)? {
        return Err(failure(
            v,
            "invalid_input",
            &format!("invalid {name}"),
            400.,
        )?);
    }
    Ok(v)
}
fn ctx<'a>(s: L<'a>, key: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    call(b(s, c"taskShellContext")?, key, args)
}
fn history<'a>(s: L<'a>, key: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    call(b(s, c"taskShellPorts")?.get(c"historyContext")?, key, args)
}
fn owns<'a>(s: L<'a>, id: L<'a>) -> Result<L<'a>> {
    call(s.get(c"store")?, c"taskBySession", &[id])
}
fn indexed<'a>(s: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let value = dep(s, c"getTask", &[id])?;
    if value.truthy()? && object(value)? {
        Ok(value)
    } else {
        null(s)
    }
}
fn assert_writable<'a>(s: L<'a>, id: L<'a>) -> Result<L<'a>> {
    if optional(d(s)?, c"isTaskLifecycleBusy", &[id])?.truthy()? {
        return Err(fail(s, "task_busy")?);
    }
    if optional(d(s)?, c"isDeletedTask", &[id])?.truthy()? {
        return Err(fail(s, "task_deleted")?);
    }
    let task = indexed(s, id)?;
    if task.optional(c"deleting")?.truthy()? {
        return Err(fail(s, "task_deleting")?);
    }
    if task.optional(c"status")?.is_string("archived")? {
        return Err(fail(s, "task_archived")?);
    }
    undef(s)
}
fn capacity<'a>(s: L<'a>, dir: L<'a>) -> Result<bool> {
    call(
        b(s, c"taskShellCapacity")?,
        c"directoryAtCapacity",
        &[s.get(c"store")?, dir],
    )?
    .truthy()
}
fn ensure_slot<'a>(s: L<'a>, dir: L<'a>, excluded: L<'a>) -> Result<L<'a>> {
    async_result(s, || {
        if !capacity(s, dir)? {
            return undef(s);
        }
        let f = frame(s, &[("dir", dir)])?;
        let list_fn = function(s, "tasks", 0, 0, |s, _| rows(s, "task"))?;
        let full_fn = function(f, "atCapacity", 0, 0, |f, _| {
            flag(f, capacity(frame_owner(f)?, f.get(c"dir")?)?)
        })?;
        then(
            optional(
                d(s)?,
                c"evictTaskForCapacity",
                &[dir, list_fn, full_fn, excluded],
            )?,
            f,
            |f, _| {
                let s = frame_owner(f)?;
                if capacity(s, f.get(c"dir")?)? {
                    let max = b(s, c"taskShellCapacity")?.get(c"MAX_TASKS_PER_DIRECTORY")?;
                    return Err(failure(
                        s,
                        "task_shell_task_limit",
                        &format!("Task limit reached ({} tasks/project)", fold_string(max)?),
                        409.,
                    )?);
                }
                undef(s)
            },
        )
    })
}
fn shell<'a>(s: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let value = get(s, "shell", identifier(id, "shellId")?)?;
    if !value.truthy()? {
        return Err(failure(s, "shell_not_found", "shell_not_found", 404.)?);
    }
    if value.get(c"standalone")?.undefined()? {
        let source = dep(s, c"getRecord", &[value.get(c"sourceSessionId")?])?;
        value.set(
            c"standalone",
            flag(
                s,
                source.optional(c"taskBoundTaskId")?.truthy()?
                    && !source.get(c"workspaceOwnerSessionId")?.truthy()?,
            )?,
        )?;
        set(s, "shell", value.get(c"id")?, value)?;
    }
    Ok(value)
}
fn task_for<'a>(s: L<'a>, shell: L<'a>, id: L<'a>, linked: bool) -> Result<L<'a>> {
    let task = get(s, "task", identifier(id, "taskId")?)?;
    if !task.truthy()? {
        return Err(failure(s, "task_not_found", "task_not_found", 404.)?);
    }
    if !task.get(c"dirId")?.equals(shell.get(c"dirId")?)? {
        return Err(failure(
            s,
            "project_mismatch",
            "Tasks must belong to the same project",
            403.,
        )?);
    }
    if linked && !get(s, "link", key_pair(shell.get(c"id")?, id)?)?.truthy()? {
        return Err(fail(s, "task_not_linked")?);
    }
    Ok(task)
}
fn linked<'a>(s: L<'a>, sh: L<'a>) -> Result<L<'a>> {
    let entries = call(s.get(c"store")?, c"cachedEntries", &[text(s, "link")?])?;
    let ids = map(
        filter(entries, |e| {
            e.element(1)?.get(c"shellId")?.equals(sh.get(c"id")?)
        })?,
        |e| e.element(1)?.get(c"taskId"),
    )?;
    filter(
        call(s.get(c"store")?, c"cachedList", &[text(s, "task")?])?,
        |task| has(ids, task.get(c"id")?),
    )
}
fn shell_target<'a>(s: L<'a>, sh: L<'a>) -> Result<L<'a>> {
    let current = if sh.get(c"currentTaskId")?.truthy()? {
        task_for(s, sh, sh.get(c"currentTaskId")?, true)?
    } else {
        null(s)?
    };
    let execution = if current.optional(c"ready")?.truthy()? {
        current.get(c"sessionId")?
    } else {
        sh.get(c"sourceSessionId")?
    };
    if !dep(s, c"getRecord", &[execution])?
        .optional(c"dirId")?
        .equals(sh.get(c"dirId")?)?
    {
        return Err(fail(s, "source_session_missing")?);
    }
    fields(
        s,
        &[
            ("shellId", sh.get(c"id")?),
            ("sourceSessionId", sh.get(c"sourceSessionId")?),
            ("taskId", or!(current.optional(c"id")?, null(s)?)?),
            ("executionSessionId", execution),
        ],
    )
}
fn existing<'a>(s: L<'a>, sid: L<'a>) -> Result<L<'a>> {
    let source = dep(s, c"getRecord", &[sid])?;
    let owner = owns(s, sid)?;
    if owner.truthy()? && !owner.get(c"adopted")?.truthy()? {
        let origin = if owner.get(c"ownerShellId")?.truthy()? {
            fields(s, &[("shellId", owner.get(c"ownerShellId")?)])?
        } else {
            call(s.get(c"store")?, c"linkByTask", &[owner.get(c"id")?])?
        };
        let parent = if origin.truthy()? {
            get(s, "shell", origin.get(c"shellId")?)?
        } else {
            null(s)?
        };
        if parent
            .optional(c"dirId")?
            .equals(source.optional(c"dirId")?)?
        {
            return Ok(parent);
        }
    }
    get(s, "shell", id_hash(s, "sh_", sid, 24.)?)
}
fn publish<'a>(s: L<'a>, sid: L<'a>) -> Result<()> {
    if !d(s)?.get(c"onStateTargetChanged")?.truthy()? {
        return Ok(());
    }
    call(s.get(c"changedSources")?, c"add", &[sid])?;
    let f = frame(s, &[("sid", sid)])?;
    call(
        s.get(c"ports")?,
        c"queueMicrotask",
        &[function(f, "publishStateTarget", 0, 0, |f, _| {
            let s = frame_owner(f)?;
            if !call(s.get(c"changedSources")?, c"delete", &[f.get(c"sid")?])?.truthy()? {
                return undef(s);
            }
            if let Err(error) = call(d(s)?, c"onStateTargetChanged", &[f.get(c"sid")?]) {
                let e = caught(s, &error)?;
                warn(s, "[task-shell] state projection failed", error_clean(e)?)?;
            }
            undef(s)
        })?],
    )?;
    Ok(())
}
fn save_shell<'a>(s: L<'a>, id: L<'a>, value: L<'a>) -> Result<()> {
    let previous = get(s, "shell", id)?;
    set(s, "shell", id, value)?;
    if !previous
        .optional(c"currentTaskId")?
        .equals(value.get(c"currentTaskId")?)?
    {
        publish(s, value.get(c"sourceSessionId")?)?;
    }
    Ok(())
}
fn chat_scope<'a>(s: L<'a>, id: L<'a>, sid: L<'a>) -> Result<L<'a>> {
    let sh = shell(s, id)?;
    let ids = arr(s, &[sh.get(c"sourceSessionId")?])?;
    for task in list(linked(s, sh)?)? {
        push(ids, task.get(c"sessionId")?)?;
    }
    let ids = filter(unique(ids)?, |id| {
        dep(s, c"getRecord", &[id])?
            .optional(c"dirId")?
            .equals(sh.get(c"dirId")?)
    })?;
    if sid.truthy()? && !has(ids, sid)? {
        return Err(failure(
            s,
            "task_not_linked",
            "Execution is outside this shell",
            403.,
        )?);
    }
    let target = shell_target(s, sh)?;
    let code = if target.get(c"taskId")?.truthy()? {
        call(
            call(
                string(or!(
                    optional(d(s)?, c"taskShortCode", &[target.get(c"taskId")?])?,
                    text(s, "")?,
                )?)?,
                c"trim",
                &[],
            )?,
            c"toUpperCase",
            &[],
        )?
    } else {
        text(s, "")?
    };
    let valid = call(
        s.global()?
            .get(c"RegExp")?
            .construct(&[text(s, "^[0-9A-Z]{4}$")?])?,
        c"test",
        &[code],
    )?
    .truthy()?;
    patch(
        target,
        &[
            ("sessionIds", ids),
            ("activeSessionId", target.get(c"executionSessionId")?),
            ("taskShortCode", if valid { code } else { text(s, "")? }),
        ],
    )
}
fn runtime_fields(record: L<'_>) -> Result<L<'_>> {
    let out = fields(record, &[])?;
    for k in [
        c"cli",
        c"model",
        c"provider",
        c"providerSelection",
        c"effort",
        c"claudeWorkflow",
        c"preferSubtasks",
        c"agent",
    ] {
        let v = record.optional(k)?;
        if !v.undefined()? {
            out.set(k, v)?;
        }
    }
    Ok(out)
}
fn snapshots<'a>(s: L<'a>, sh: L<'a>, excluded: L<'a>) -> Result<L<'a>> {
    let tasks = filter(linked(s, sh)?, |r| Ok(!r.get(c"id")?.equals(excluded)?))?;
    call(tasks, c"reverse", &[])?;
    let out = array(s)?;
    if length(tasks)? == 0 {
        return Ok(out);
    }
    let buckets = s.global()?.get(c"Map")?.construct(&[])?;
    for task in list(tasks)? {
        call(
            buckets,
            c"set",
            &[
                task.get(c"id")?,
                fields(s, &[("total", num(s, 0.)?), ("items", array(s)?)])?,
            ],
        )?;
    }
    for sid in list(chat_scope(s, sh.get(c"id")?, null(s)?)?.get(c"sessionIds")?)? {
        let records = dep(s, c"getHistory", &[sid])?;
        let mut limit = length(records)?;
        if optional(d(s)?, c"getLiveState", &[sid])?
            .optional(c"isStreaming")?
            .truthy()?
        {
            for (i, m) in list(records)?.iter().enumerate() {
                if m.get(c"role")?.is_string("user")? {
                    limit = i;
                }
            }
        }
        let per_session = s.global()?.get(c"Map")?.construct(&[])?;
        for message in list(slice(records, 0., Some(limit as f64))?)?.iter().rev() {
            if !message.truthy()? {
                continue;
            }
            let bucket = call(buckets, c"get", &[message.get(c"taskId")?])?;
            if !bucket.truthy()? {
                continue;
            }
            bucket.set(c"total", num(s, bucket.get(c"total")?.number()? + 1.)?)?;
            let mut state = call(per_session, c"get", &[message.get(c"taskId")?])?;
            if !state.truthy()? {
                state = fields(s, &[("tail", array(s)?), ("needUser", flag(s, true)?)])?;
                call(per_session, c"set", &[message.get(c"taskId")?, state])?;
            }
            if length(state.get(c"tail")?)? < 10
                || (state.get(c"needUser")?.truthy()? && message.get(c"role")?.is_string("user")?)
            {
                push(
                    state.get(c"tail")?,
                    patch(
                        *message,
                        &[
                            ("sourceSessionId", sid),
                            ("sourceMessageId", message.get(c"id")?),
                            ("contextMessageId", key_pair(sid, message.get(c"id")?)?),
                        ],
                    )?,
                )?;
                if message.get(c"role")?.is_string("user")? {
                    state.set(c"needUser", flag(s, false)?)?;
                }
            }
        }
        for entry in list(per_session)? {
            let bucket = call(buckets, c"get", &[entry.element(0)?])?;
            for m in list(entry.element(1)?.get(c"tail")?)?.iter().rev() {
                push(bucket.get(c"items")?, *m)?;
            }
        }
    }
    let mut bytes = 0.;
    for task in list(tasks)? {
        let bucket = call(buckets, c"get", &[task.get(c"id")?])?;
        let items = bucket.get(c"items")?;
        if length(items)? == 0 {
            continue;
        }
        if length(items)? > 1 {
            call(
                items,
                c"sort",
                &[function(s, "", 2, 2, |s, a| {
                    num(s, zero(a[0].get(c"ts")?)? - zero(a[1].get(c"ts")?)?)
                })?],
            )?;
        }
        let snapshot = history(
            s,
            c"historySnapshot",
            &[task.get(c"id")?, items, bucket.get(c"total")?],
        )?;
        if length(snapshot.get(c"messages")?)? == 0 {
            continue;
        }
        let size = call(
            s.get(c"ports")?.get(c"Buffer")?,
            c"byteLength",
            &[stringify(snapshot)?],
        )?
        .number()?;
        if bytes + size > 60000. {
            continue;
        }
        call(out, c"unshift", &[snapshot])?;
        bytes += size;
    }
    Ok(out)
}
fn graph<'a>(s: L<'a>, id: L<'a>, options: L<'a>) -> Result<L<'a>> {
    if !callable(d(s)?.get(c"taskGraphContext")?)? {
        return null(s);
    }
    let result = (|| {
        let value = call(d(s)?, c"taskGraphContext", &[id, options])?;
        if value.kind()? == sys::ValueType::napi_string {
            return if value.truthy()? {
                fields(s, &[("text", value), ("sources", array(s)?)])
            } else {
                null(s)
            };
        }
        if value.truthy()? && object(value)? {
            let text = string(or!(value.get(c"text")?, text(s, "")?)?)?;
            let raw = value.get(c"sources")?;
            let sources = filter(if raw.is_array()? { raw } else { array(s)? }, |r| {
                Ok(r.truthy()?
                    && r.get(c"taskId")?.kind()? == sys::ValueType::napi_string
                    && r.get(c"taskId")?.truthy()?)
            })?;
            if text.truthy()? || length(sources)? > 0 || value.get(c"candidates")?.truthy()? {
                return patch(value, &[("text", text), ("sources", sources)]);
            }
        }
        null(s)
    })();
    match result {
        Ok(value) => Ok(value),
        Err(error) => {
            let e = caught(s, &error)?;
            fields(
                s,
                &[
                    ("text", text(s, "")?),
                    ("sources", array(s)?),
                    (
                        "diagnostics",
                        arr(s, &[fields(s, &[("reason", e.get(c"message")?)])?])?,
                    ),
                ],
            )
        }
    }
}
fn snapshot_task<'a>(s: L<'a>, sid: L<'a>, task: L<'a>, turn: L<'a>) -> Result<L<'a>> {
    if super::d(s)?.get(c"snapshotTaskHistory")?.truthy()? {
        dep(s, c"snapshotTaskHistory", &[sid, task, turn])
    } else {
        ctx(
            s,
            c"snapshotHistory",
            &[
                task,
                dep(s, c"getHistory", &[sid])?,
                fields(s, &[("activeTurnId", with_default(turn, null(s)?)?)])?,
            ],
        )
    }
}
fn adoption_facts<'a>(s: L<'a>, sid: L<'a>) -> Result<L<'a>> {
    let record = dep(s, c"getRecord", &[sid])?;
    let first = flag(s, d(s)?.get(c"taskFirst")?.is_true()?)?;
    if !record.truthy()? {
        return fields(
            s,
            &[("sessionId", sid), ("record", record), ("taskFirst", first)],
        );
    }
    let owned = owns(s, sid)?;
    let pending =
        if !owned.optional(c"id")?.truthy()? && !record.get(c"taskBoundTaskId")?.truthy()? {
            if d(s)?.get(c"pendingUserInput")?.truthy()? {
                call(d(s)?, c"pendingUserInput", &[sid])?
            } else {
                record.get(c"taskState")?.optional(c"pendingUserInput")?
            }
        } else {
            null(s)?
        };
    let mut last = undef(s)?;
    for message in list(dep(s, c"getHistory", &[sid])?)?.iter().rev() {
        if message.get(c"taskId")?.truthy()?
            && !message.get(c"inherited")?.truthy()?
            && !optional(d(s)?, c"isDeletedTask", &[message.get(c"taskId")?])?.truthy()?
        {
            last = *message;
            break;
        }
    }
    let candidates = arr(
        s,
        &[
            owned.optional(c"id")?,
            record.get(c"taskBoundTaskId")?,
            pending.optional(c"taskId")?,
            record
                .get(c"taskState")?
                .optional(c"userInputSignalTaskId")?,
            last.optional(c"taskId")?,
            id_hash(s, "tsk_", arr(s, &[text(s, "adopt")?, sid])?, 32.)?,
        ],
    )?;
    let index = fields(s, &[])?;
    for id in list(unique(filter(candidates, |v| v.truthy())?)?)? {
        index.set_key(id, indexed(s, id)?)?;
    }
    let last = if last.truthy()? {
        let content = last.get(c"content")?;
        let excerpt = if content.nullish()? || content.get(c"slice")?.nullish()? {
            undef(s)?
        } else {
            call(content, c"slice", &[num(s, 0.)?, num(s, 120.)?])?
        };
        fields(
            s,
            &[
                ("taskId", last.get(c"taskId")?),
                ("taskName", last.get(c"taskName")?),
                ("content", excerpt),
            ],
        )?
    } else {
        last
    };
    fields(
        s,
        &[
            ("sessionId", sid),
            ("record", record),
            ("pending", pending),
            ("indexed", index),
            ("taskFirst", first),
            ("last", last),
        ],
    )
}
fn open<'a>(s: L<'a>, sid: L<'a>) -> Result<L<'a>> {
    identifier(sid, "sessionId")?;
    let record = dep(s, c"getRecord", &[sid])?;
    let previous = existing(s, sid)?;
    let opened = call(
        s.get(c"store")?,
        c"registerChatShell",
        &[fields(
            s,
            &[
                ("sessionId", sid),
                ("record", record),
                ("taskFirst", flag(s, d(s)?.get(c"taskFirst")?.is_true()?)?),
            ],
        )?],
    )?;
    if !previous.truthy()? {
        publish(s, opened.get(c"sourceSessionId")?)?;
    }
    Ok(opened)
}
fn adopt<'a>(s: L<'a>, sh: L<'a>, sid: L<'a>) -> Result<L<'a>> {
    let previous = shell(s, sh)?;
    let task = call(
        s.get(c"store")?,
        c"adoptChatShell",
        &[patch(adoption_facts(s, sid)?, &[("shellId", sh)])?],
    )?;
    if !previous.get(c"currentTaskId")?.truthy()? {
        publish(s, previous.get(c"sourceSessionId")?)?;
    }
    Ok(task)
}
fn locate<'a>(s: L<'a>, shell_id: L<'a>, identity: L<'a>, validate_only: bool) -> Result<L<'a>> {
    let sh = shell(s, shell_id)?;
    let id = identifier(identity.get(c"taskId")?, "taskId")?;
    if sh.get(c"standalone")?.truthy()?
        && sh.get(c"currentTaskId")?.truthy()?
        && !id.equals(sh.get(c"currentTaskId")?)?
    {
        return Err(fail(s, "standalone_task_identity_locked")?);
    }
    let index = indexed(s, id)?;
    let src = dep(s, c"getRecord", &[sh.get(c"sourceSessionId")?])?;
    if !src.truthy()? {
        return Err(fail(s, "source_session_missing")?);
    }
    let indexed_session = if index.optional(c"chatSessionId")?.truthy()? {
        dep(s, c"getRecord", &[index.get(c"chatSessionId")?])?
    } else {
        null(s)?
    };
    if validate_only {
        if indexed_session.truthy()? && !indexed_session.get(c"dirId")?.equals(sh.get(c"dirId")?)? {
            return Err(failure(
                s,
                "project_mismatch",
                "Tasks must belong to the same project",
                403.,
            )?);
        }
        let sid = if indexed_session.optional(c"kind")?.is_string("chat")? {
            indexed_session.get(c"id")?
        } else {
            task_session(s, id)?
        };
        let owned = owns(s, sid)?;
        if owned.truthy()? && !owned.get(c"id")?.equals(id)? {
            return Err(fail(s, "task_identity_mismatch")?);
        }
        return Ok(sh);
    }
    transaction(
        s,
        frame(
            s,
            &[
                ("shell", sh),
                ("id", id),
                ("identity", identity),
                ("indexed", index),
                ("source", src),
                ("indexedSession", indexed_session),
            ],
        )?,
        |f, _| {
            let s = frame_owner(f)?;
            let sh = f.get(c"shell")?;
            let id = f.get(c"id")?;
            let identity = f.get(c"identity")?;
            let index = f.get(c"indexed")?;
            let indexed_session = f.get(c"indexedSession")?;
            let mut task = get(s, "task", id)?;
            if task.truthy()? && !task.get(c"dirId")?.equals(sh.get(c"dirId")?)? {
                return Err(failure(
                    s,
                    "project_mismatch",
                    "Tasks must belong to the same project",
                    403.,
                )?);
            }
            if indexed_session.truthy()?
                && !indexed_session.get(c"dirId")?.equals(sh.get(c"dirId")?)?
            {
                return Err(failure(
                    s,
                    "project_mismatch",
                    "Tasks must belong to the same project",
                    403.,
                )?);
            }
            let title = or!(
                slice(
                    call(
                        string(or!(
                            or!(
                                or!(index.optional(c"title")?, identity.get(c"taskText")?)?,
                                identity.get(c"title")?,
                            )?,
                            id,
                        )?)?,
                        c"trim",
                        &[],
                    )?,
                    0.,
                    Some(120.),
                )?,
                id,
            )?;
            if !task.truthy()? {
                if capacity(s, sh.get(c"dirId")?)? {
                    return Err(failure(
                        s,
                        "task_shell_task_limit",
                        &format!(
                            "Task limit reached ({} tasks/project)",
                            fold_string(
                                b(s, c"taskShellCapacity")?.get(c"MAX_TASKS_PER_DIRECTORY")?
                            )?
                        ),
                        429.,
                    )?);
                }
                let sid = if indexed_session.optional(c"kind")?.is_string("chat")? {
                    indexed_session.get(c"id")?
                } else {
                    task_session(s, id)?
                };
                let owned = owns(s, sid)?;
                if owned.truthy()? && !owned.get(c"id")?.equals(id)? {
                    return Err(fail(s, "task_identity_mismatch")?);
                }
                task = fields(
                    s,
                    &[
                        ("id", id),
                        ("dirId", sh.get(c"dirId")?),
                        ("sessionId", sid),
                        ("title", title),
                        ("ownerShellId", sh.get(c"id")?),
                        ("taskFirst", flag(s, d(s)?.get(c"taskFirst")?.is_true()?)?),
                        ("parentTaskId", null(s)?),
                        ("snapshotIds", array(s)?),
                        ("ready", flag(s, indexed_session.truthy()?)?),
                        ("adopted", flag(s, indexed_session.truthy()?)?),
                        ("createdAt", clock(s)?),
                        ("runtime", runtime_fields(f.get(c"source")?)?),
                    ],
                )?;
                set(s, "task", id, task)?;
            } else if index.optional(c"title")?.truthy()?
                && !task.get(c"title")?.equals(index.get(c"title")?)?
            {
                task.set(
                    c"title",
                    slice(string(index.get(c"title")?)?, 0., Some(120.))?,
                )?;
                set(s, "task", id, task)?;
            }
            set(
                s,
                "link",
                key_pair(sh.get(c"id")?, id)?,
                fields(s, &[("shellId", sh.get(c"id")?), ("taskId", id)])?,
            )?;
            Ok(task)
        },
    )
}
fn task_session<'a>(s: L<'a>, id: L<'a>) -> Result<L<'a>> {
    call(
        text(s, "task-")?,
        c"concat",
        &[call(
            id,
            c"replace",
            &[
                s.global()?
                    .get(c"RegExp")?
                    .construct(&[text(s, "^tsk_")?])?,
                text(s, "")?,
            ],
        )?],
    )
}
fn check_capacity<'a>(s: L<'a>, task: L<'a>) -> Result<L<'a>> {
    async_result(s, || {
        let others = filter(rows(s, "task")?, |t| {
            Ok(!t.get(c"id")?.equals(task.get(c"id")?)?
                && t.get(c"dirId")?.equals(task.get(c"dirId")?)?
                && t.get(c"ready")?.truthy()?)
        })?;
        let promises = map(others, |t| {
            then(
                async_result(s, || dep(s, c"getExecution", &[t.get(c"sessionId")?]))?,
                t,
                |t, a| fields(t, &[("id", t.get(c"id")?), ("busy", a[0].get(c"busy")?)]),
            )
        })?;
        then(
            call(s.global()?.get(c"Promise")?, c"all", &[promises])?,
            frame(s, &[("task", task)])?,
            |f, a| {
                let s = frame_owner(f)?;
                let task = f.get(c"task")?;
                let occupied = unique(map(
                    filter(a[0], |v| Ok(!v.get(c"busy")?.is_false()?))?,
                    |v| v.get(c"id"),
                )?)?;
                for id in list(s.get(c"launching")?)? {
                    if !id.equals(task.get(c"id")?)?
                        && get(s, "task", id)?
                            .optional(c"dirId")?
                            .equals(task.get(c"dirId")?)?
                        && !has(occupied, id)?
                    {
                        push(occupied, id)?;
                    }
                }
                let max = s.get(c"maxConcurrent")?.number()?;
                if length(occupied)? as f64 >= max {
                    return Err(failure(s,"task_shell_capacity",&format!("At most {max} occupied tasks per project; retry this delivery when capacity is available"),429.)?);
                }
                undef(s)
            },
        )
    })
}
fn normalize<'a>(s: L<'a>, raw: L<'a>, dispatch: bool) -> Result<L<'a>> {
    match call(native(s)?, c"taskShellInput", &[raw, flag(s, dispatch)?]) {
        Ok(v) => Ok(v),
        Err(error) => {
            let e = caught(s, &error)?;
            let message = e.get(c"message")?;
            if !call(message, c"startsWith", &[text(s, "TASK_RULE:")?])?.truthy()? {
                return Err(e.throw_error());
            }
            let detail = call(
                s.global()?.get(c"JSON")?,
                c"parse",
                &[slice(message, 10., None)?],
            )?;
            Err(failure(
                s,
                &fold_string(detail.get(c"code")?)?,
                &fold_string(detail.get(c"message")?)?,
                detail.get(c"status")?.number()?,
            )?)
        }
    }
}
fn reserve_commit<'a>(f: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let s = frame_owner(f)?;
    let target = f.get(c"target")?;
    let sh = f.get(c"shell")?;
    let payload = f.get(c"payload")?;
    let receipt_id = f.get(c"receiptId")?;
    let delivery = f.get(c"delivery")?;
    if target.truthy()? {
        assert_writable(s, target.get(c"id")?)?;
    }
    let source = if !target.truthy()? {
        dep(s, c"getRecord", &[sh.get(c"sourceSessionId")?])?
    } else {
        flag(s, false)?
    };
    let state = f.get(c"execution")?;
    let pending = state.optional(c"pending")?;
    let state = if state.truthy()? {
        fields(
            s,
            &[
                ("busy", state.get(c"busy")?),
                ("turnId", state.get(c"turnId")?),
                (
                    "pending",
                    if pending.truthy()? {
                        pick(pending, &[c"resolved", c"requestId", c"taskId"])?
                    } else {
                        pending
                    },
                ),
            ],
        )?
    } else {
        state
    };
    let saving = if payload.get(c"intent")?.is_string("work")?
        && !get(s, "receipt", receipt_id)?.truthy()?
    {
        ctx(
            s,
            c"estimateTokens",
            &[ctx(
                s,
                c"renderSnapshots",
                &[snapshots(s, sh, target.optional(c"id")?)?],
            )?],
        )?
    } else {
        null(s)?
    };
    let result = rule(
        s,
        fields(
            s,
            &[
                ("action", text(s, "reserveReceipt")?),
                ("shellId", sh.get(c"id")?),
                ("sourceSessionId", sh.get(c"sourceSessionId")?),
                ("dirId", sh.get(c"dirId")?),
                ("payloadJson", stringify(payload)?),
                ("receiptId", receipt_id),
                ("fingerprint", f.get(c"fingerprint")?),
                ("targetId", f.get(c"selectedTaskId")?),
                ("targetSessionId", target.optional(c"sessionId")?),
                ("observedClaim", f.get(c"observedClaim")?),
                ("state", state),
                (
                    "expectedCursorSet",
                    flag(s, !payload.get(c"expectedCursorVersion")?.nullish()?)?,
                ),
                (
                    "snapshotBodies",
                    map(call(f.get(c"contexts")?, c"values", &[])?, stringify)?,
                ),
                ("taskFirst", flag(s, d(s)?.get(c"taskFirst")?.is_true()?)?),
                (
                    "sourceRuntime",
                    if source.truthy()? {
                        runtime_fields(source)?
                    } else {
                        null(s)?
                    },
                ),
                (
                    "record",
                    if target.truthy()? {
                        fields(
                            s,
                            &[(
                                "rolePrompt",
                                dep(s, c"getRecord", &[target.get(c"sessionId")?])?
                                    .optional(c"rolePrompt")?,
                            )],
                        )?
                    } else {
                        null(s)?
                    },
                ),
                (
                    "directory",
                    fields(
                        s,
                        &[(
                            "rolePrompt",
                            optional(d(s)?, c"getDirectory", &[sh.get(c"dirId")?])?
                                .optional(c"rolePrompt")?,
                        )],
                    )?,
                ),
                ("estimatedTokens", saving),
                (
                    "delivery",
                    fields(
                        s,
                        &[
                            ("taskIdentityLocked", delivery.get(c"taskIdentityLocked")?),
                            ("supervisorAnswer", delivery.get(c"supervisorAnswer")?),
                            (
                                "taskMetadata",
                                or!(delivery.get(c"taskMetadata")?, null(s)?)?,
                            ),
                            ("dispatch", or!(delivery.get(c"dispatch")?, null(s)?)?),
                        ],
                    )?,
                ),
            ],
        )?,
    )?;
    if result.get(c"created")?.truthy()? {
        patch(result.get(c"receipt")?, &[("payload", payload)])
    } else {
        result.get(c"receipt")
    }
}
fn reserve_context<'a>(f: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let s = frame_owner(f)?;
    let ids = f.get(c"references")?;
    let i = f.get(c"index")?.number()? as u32;
    let sh = f.get(c"shell")?;
    let payload = f.get(c"payload")?;
    if (i as usize) < length(ids)? {
        let id = ids.element(i)?;
        f.set(c"index", num(f, i as f64 + 1.)?)?;
        let task = task_for(s, sh, id, true)?;
        f.set(c"contextTask", task)?;
        return then(
            dep(s, c"getExecution", &[task.get(c"sessionId")?])?,
            f,
            |f, a| {
                let s = frame_owner(f)?;
                let task = f.get(c"contextTask")?;
                let state = a[0];
                if has(f.get(c"payload")?.get(c"dependsOn")?, task.get(c"id")?)?
                    && (!state.get(c"busy")?.is_false()? || !state.get(c"completed")?.truthy()?)
                {
                    return Err(fail(s, "dependency_not_ready")?);
                }
                let snapshot = snapshot_task(
                    s,
                    task.get(c"sessionId")?,
                    task.get(c"id")?,
                    if state.get(c"busy")?.truthy()? {
                        state.get(c"turnId")?
                    } else {
                        null(s)?
                    },
                )?;
                call(f.get(c"contexts")?, c"set", &[task.get(c"id")?, snapshot])?;
                reserve_context(f, &mut [])
            },
        );
    }
    if !f.get(c"target")?.truthy()?
        && payload.get(c"intent")?.is_string("work")?
        && !get(s, "receipt", f.get(c"receiptId")?)?.truthy()?
        && capacity(s, sh.get(c"dirId")?)?
    {
        let current = shell(s, sh.get(c"id")?)?;
        if !f.get(c"delivery")?.get(c"taskIdentityLocked")?.truthy()?
            && !payload.get(c"expectedCursorVersion")?.nullish()?
            && !payload
                .get(c"expectedCursorVersion")?
                .equals(or!(current.get(c"cursorVersion")?, num(s, 0.)?)?)?
        {
            return Err(failure(
                s,
                "stale_shell_cursor",
                "The current task changed; refresh before sending",
                409.,
            )?);
        }
        if !dep(s, c"getRecord", &[sh.get(c"sourceSessionId")?])?.truthy()? {
            return Err(fail(s, "source_session_missing")?);
        }
        return then(
            ensure_slot(
                s,
                sh.get(c"dirId")?,
                arr(s, &[sh.get(c"currentTaskId")?, sh.get(c"defaultTaskId")?])?,
            )?,
            f,
            reserve_commit,
        );
    }
    reserve_commit(f, &mut [])
}
fn reserve<'a>(
    s: L<'a>,
    sh: L<'a>,
    payload: L<'a>,
    id: L<'a>,
    fingerprint: L<'a>,
    delivery: L<'a>,
) -> Result<L<'a>> {
    async_result(s, || {
        if sh.get(c"standalone")?.truthy()? && payload.get(c"newTask")?.truthy()? {
            return Err(fail(s, "standalone_task_identity_locked")?);
        }
        let selected = if payload.get(c"newTask")?.truthy()? {
            null(s)?
        } else {
            or!(
                or!(
                    or!(payload.get(c"taskId")?, sh.get(c"currentTaskId")?)?,
                    sh.get(c"defaultTaskId")?,
                )?,
                null(s)?,
            )?
        };
        let target = if selected.truthy()? {
            task_for(s, sh, selected, true)?
        } else {
            null(s)?
        };
        if target.truthy()? {
            assert_writable(s, target.get(c"id")?)?;
        }
        let claim = if target.truthy()? {
            get(s, "claim", target.get(c"id")?)?.optional(c"receiptId")?
        } else {
            null(s)?
        };
        let f = frame(
            s,
            &[
                ("shell", sh),
                ("payload", payload),
                ("receiptId", id),
                ("fingerprint", fingerprint),
                ("delivery", delivery),
                ("target", target),
                ("selectedTaskId", selected),
                ("observedClaim", claim),
            ],
        )?;
        let pending = if target.truthy()? {
            dep(s, c"getExecution", &[target.get(c"sessionId")?])?
        } else {
            null(s)?
        };
        then(pending, f, |f, a| {
            f.set(c"execution", a[0])?;
            let payload = f.get(c"payload")?;
            f.set(
                c"references",
                unique(call(
                    payload.get(c"contextTaskIds")?,
                    c"concat",
                    &[payload.get(c"dependsOn")?],
                )?)?,
            )?;
            f.set(c"contexts", f.global()?.get(c"Map")?.construct(&[])?)?;
            f.set(c"index", num(f, 0.)?)?;
            reserve_context(f, &mut [])
        })
    })
}
// Match the original per-delivery effect object: constructor-captured callbacks
// are invoked as its methods, while prepareExecution/dispatch read live ports.
fn delivery_effects(s: L<'_>) -> Result<L<'_>> {
    let captured = super::d(s)?;
    let effects = fields(
        s,
        &[(
            "capacity",
            function(s, "checkCapacity", 1, 1, |s, a| check_capacity(s, a[0]))?,
        )],
    )?;
    for key in [
        c"createExecution",
        c"indexTask",
        c"getExecution",
        c"cancel",
        c"send",
    ] {
        effects.set(key, captured.get(key)?)?;
    }
    let env = crate::host_methods::env(s);
    let prepare =
        crate::host_methods::variadic_method(&env, s, "prepareExecution", 0, |s, args| {
            call(d(s)?, c"prepareExecution", args)
        })?;
    effects.set(
        c"prepareExecution",
        crate::host_methods::raw(s, prepare.raw()),
    )?;
    effects.set(
        c"dispatch",
        function(s, "dispatch", 3, 3, |s, args| {
            assert_writable(s, args[2].get(c"taskId")?)?;
            call(d(s)?, c"dispatch", args)
        })?,
    )?;
    Ok(effects)
}
fn delivery_step<'a>(f: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let s = frame_owner(f)?;
    if !a.is_empty() {
        f.set(c"value", a[0])?;
    }
    let next = rule(
        s,
        fields(
            s,
            &[
                ("action", text(s, "deliveryStep")?),
                ("receiptId", f.get(c"receipt")?.get(c"id")?),
                ("phase", f.get(c"phase")?),
                ("value", f.get(c"value")?),
                (
                    "unifiedAdmission",
                    flag(s, d(s)?.get(c"unifiedAdmission")?.is_true()?)?,
                ),
                (
                    "prepareExecution",
                    flag(s, callable(d(s)?.get(c"prepareExecution")?)?)?,
                ),
            ],
        )?,
    )?;
    if next.get(c"done")?.truthy()? {
        if next.get(c"stateSource")?.truthy()? {
            publish(s, next.get(c"stateSource")?)?;
        }
        return next.get(c"result");
    }
    f.set(c"phase", next.get(c"phase")?)?;
    let effects = f.get(c"effects")?;
    let effect = effects.get_key(next.get(c"effect")?)?;
    let args = list(next.get(c"args")?)?;
    then(effect.call(effects, &args)?, f, delivery_step)
}
fn deliver<'a>(s: L<'a>, receipt: L<'a>) -> Result<L<'a>> {
    async_result(s, || {
        let task = or!(
            get(s, "task", receipt.get(c"taskId")?)?,
            fields(s, &[("id", receipt.get(c"taskId")?)])?,
        )?;
        let needs = receipt.get(c"payload")?.get(c"intent")?.is_string("work")?
            && !receipt.get(c"status")?.is_string("accepted")?;
        let effects = delivery_effects(s)?;
        if needs {
            call(s.get(c"launching")?, c"add", &[task.get(c"id")?])?;
        }
        let f = frame(
            s,
            &[
                ("receipt", receipt),
                ("task", task),
                ("needsCapacity", flag(s, needs)?),
                ("effects", effects),
                ("phase", text(s, "begin")?),
                ("value", undef(s)?),
            ],
        )?;
        let pending = async_result(s, || delivery_step(f, &mut []))?;
        let pending = recover(pending, f, |f, a| {
            let s = frame_owner(f)?;
            let receipt = f.get(c"receipt")?;
            let error = a[0];
            if receipt.get(c"status")?.is_string("accepted")? {
                return Err(error.throw_error());
            }
            let cleaned = error_clean(error)?;
            let delivery_error = error_value(s, &fold_string(cleaned.get(c"message")?)?)?;
            delivery_error.set(c"code", cleaned.get(c"code")?)?;
            delivery_error.set(
                c"status",
                or!(
                    or!(error.get(c"status")?, error.get(c"statusCode")?)?,
                    num(s, 500.)?,
                )?,
            )?;
            delivery_error.set(c"receiptId", receipt.get(c"id")?)?;
            delivery_error.set(c"taskId", f.get(c"task")?.get(c"id")?)?;
            delivery_error.set(
                c"notDelivered",
                flag(s, error.get(c"code")?.is_string("stale_control")?)?,
            )?;
            match rule(
                s,
                fields(
                    s,
                    &[
                        ("action", text(s, "settleReceipt")?),
                        ("receiptId", receipt.get(c"id")?),
                        ("error", cleaned),
                    ],
                )?,
            ) {
                Ok(settled) => {
                    if settled.optional(c"result")?.truthy()? {
                        return settled.get(c"result");
                    }
                }
                Err(error) => {
                    let e = caught(s, &error)?;
                    delivery_error.set(c"cause", e)?;
                }
            }
            Err(delivery_error.throw_error())
        })?;
        call(
            pending,
            c"finally",
            &[function(f, "releaseLaunch", 0, 0, |f, _| {
                if f.get(c"needsCapacity")?.truthy()? {
                    call(
                        frame_owner(f)?.get(c"launching")?,
                        c"delete",
                        &[f.get(c"task")?.get(c"id")?],
                    )?;
                }
                undef(f)
            })?],
        )
    })
}
fn deliver_input<'a>(
    s: L<'a>,
    sh: L<'a>,
    payload: L<'a>,
    id: L<'a>,
    fingerprint: L<'a>,
    delivery: L<'a>,
) -> Result<L<'a>> {
    async_result(s, || {
        let receipt = get(s, "receipt", id)?;
        if receipt.truthy()? && !receipt.get(c"fingerprint")?.equals(fingerprint)? {
            return Err(fail(s, "idempotency_conflict")?);
        }
        let pending = call(s.get(c"flights")?, c"get", &[id])?;
        if pending.truthy()? {
            return Ok(pending);
        }
        let run = async_result(s, || {
            if receipt.truthy()? {
                deliver(s, receipt)
            } else {
                then(
                    reserve(s, sh, payload, id, fingerprint, delivery)?,
                    s,
                    |s, a| deliver(s, a[0]),
                )
            }
        })?;
        flight(s, id, run)
    })
}
fn send_input<'a>(s: L<'a>, id: L<'a>, raw: L<'a>, delivery: L<'a>) -> Result<L<'a>> {
    async_result(s, || {
        let sh = shell(s, id)?;
        let payload = normalize(s, raw, delivery.get(c"dispatch")?.truthy()?)?;
        if delivery.get(c"supervisorAnswer")?.is_true()?
            && !payload.get(c"intent")?.is_string("answer")?
        {
            return Err(fail(s, "invalid_control")?);
        }
        let id = id_hash(
            s,
            "sr_",
            arr(s, &[sh.get(c"id")?, payload.get(c"clientMsgId")?])?,
            40.,
        )?;
        let input = if delivery.get(c"dispatch")?.truthy()? {
            arr(s, &[payload, delivery.get(c"dispatch")?])?
        } else if delivery.get(c"supervisorAnswer")?.is_true()? {
            arr(
                s,
                &[payload, fields(s, &[("supervisorAnswer", flag(s, true)?)])?],
            )?
        } else {
            payload
        };
        deliver_input(s, sh, payload, id, hash(s, input)?, delivery)
    })
}
fn purge<'a>(s: L<'a>, ids: L<'a>) -> Result<L<'a>> {
    transaction(s, frame(s, &[("ids", ids)])?, |f, _| {
        let s = frame_owner(f)?;
        let ids = f.get(c"ids")?;
        let snapshots = array(s)?;
        for t in list(filter(rows(s, "task")?, |t| has(ids, t.get(c"id")?))?)? {
            for id in list(empty_or(t.get(c"snapshotIds")?)?)? {
                if !has(snapshots, id)? {
                    push(snapshots, id)?;
                }
            }
        }
        call(
            s.get(c"store")?,
            c"purgeTaskRefs",
            &[
                strings(
                    s,
                    &[
                        "task",
                        "link",
                        "claim",
                        "receipt",
                        "answer",
                        "fork",
                        "task-separation",
                        "context-ledger",
                        "context-source",
                    ],
                )?,
                ids,
            ],
        )?;
        let remaining = rows(s, "task")?;
        let occupied = map(remaining, |t| t.get(c"ownerShellId"))?;
        for sh in list(rows(s, "shell")?)? {
            if sh.get(c"standalone")?.truthy()?
                && has(ids, sh.get(c"defaultTaskId")?)?
                && !has(occupied, sh.get(c"id")?)?
            {
                remove(s, "shell", sh.get(c"id")?)?;
                continue;
            }
            if has(ids, sh.get(c"currentTaskId")?)? || has(ids, sh.get(c"defaultTaskId")?)? {
                for k in [c"currentTaskId", c"defaultTaskId"] {
                    if has(ids, sh.get(k)?)? {
                        sh.set(k, null(s)?)?;
                    }
                }
                sh.set(
                    c"cursorVersion",
                    num(s, zero(sh.get(c"cursorVersion")?)? + 1.)?,
                )?;
                save_shell(s, sh.get(c"id")?, sh)?;
            }
        }
        let used = array(s)?;
        for t in list(remaining)? {
            for id in list(empty_or(t.get(c"snapshotIds")?)?)? {
                push(used, id)?;
            }
        }
        for id in list(snapshots)? {
            if !has(used, id)? {
                remove(s, "snapshot", id)?;
            }
        }
        undef(s)
    })?;
    undef(s)
}
fn resolve_task<'a>(s: L<'a>, id: L<'a>, identity: L<'a>) -> Result<L<'a>> {
    async_result(s, || {
        assert_writable(s, identity.get(c"taskId")?)?;
        let f = frame(s, &[("id", id), ("identity", identity)])?;
        if !get(s, "task", identity.get(c"taskId")?)?.truthy()? {
            let owner = locate(s, id, identity, true)?;
            then(
                ensure_slot(
                    s,
                    owner.get(c"dirId")?,
                    arr(
                        s,
                        &[owner.get(c"currentTaskId")?, owner.get(c"defaultTaskId")?],
                    )?,
                )?,
                f,
                resolve_finish,
            )
        } else {
            resolve_finish(f, &mut [])
        }
    })
}
fn resolve_finish<'a>(f: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let s = frame_owner(f)?;
    let task = locate(s, f.get(c"id")?, f.get(c"identity")?, false)?;
    let sh = shell(s, f.get(c"id")?)?;
    if !call(s.get(c"actions")?, c"ownerOf", &[task])?
        .optional(c"id")?
        .equals(f.get(c"id")?)?
    {
        return Err(fail(s, "task_owner_mismatch")?);
    }
    f.set(c"task", task)?;
    f.set(c"shell", sh)?;
    transaction(s, f, |f, _| {
        let s = frame_owner(f)?;
        let sh = f.get(c"shell")?;
        let task = f.get(c"task")?;
        sh.set(
            c"cursorVersion",
            num(s, zero(sh.get(c"cursorVersion")?)? + 1.)?,
        )?;
        sh.set(c"cursorReceiptId", null(s)?)?;
        sh.set(c"currentTaskId", task.get(c"id")?)?;
        sh.set(c"defaultTaskId", task.get(c"id")?)?;
        save_shell(s, sh.get(c"id")?, sh)?;
        Ok(task)
    })
}
fn refill<'a>(s: L<'a>, sid: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let task = owns(s, sid)?;
    if !task.truthy()? {
        return Err(failure(
            s,
            "task_shell_context_unavailable",
            "This turn is not owned by a task shell",
            404.,
        )?);
    }
    let mut receipt = if options.get(c"receiptId")?.truthy()? {
        get(s, "receipt", options.get(c"receiptId")?)?
    } else {
        null(s)?
    };
    if !receipt.truthy()? || !receipt.get(c"taskId")?.equals(task.get(c"id")?)? {
        let claim = get(s, "claim", task.get(c"id")?)?;
        receipt = if claim.truthy()? {
            get(s, "receipt", claim.get(c"receiptId")?)?
        } else {
            null(s)?
        };
    }
    if !receipt.truthy()? || !receipt.get(c"taskId")?.equals(task.get(c"id")?)? {
        return Err(failure(
            s,
            "task_shell_context_unavailable",
            "No active task-shell delivery was found",
            409.,
        )?);
    }
    let sh = shell(s, receipt.get(c"shellId")?)?;
    let query = spread(options)?;
    query.delete(c"receiptId")?;
    let records = if query.get(c"task_id")?.truthy()? {
        history(
            s,
            c"relatedHistory",
            &[fields(
                s,
                &[
                    ("store", s.get(c"store")?),
                    ("targetId", query.get(c"task_id")?),
                    ("getTask", super::d(s)?.get(c"getTask")?),
                    ("getRecord", super::d(s)?.get(c"getRecord")?),
                    ("getHistory", super::d(s)?.get(c"getHistory")?),
                    ("getLiveState", d(s)?.get(c"getLiveState")?),
                    ("isDeletedTask", d(s)?.get(c"isDeletedTask")?),
                ],
            )?],
        )?
    } else {
        history(
            s,
            c"shellRecords",
            &[
                chat_scope(s, sh.get(c"id")?, null(s)?)?,
                super::d(s)?.get(c"getHistory")?,
                d(s)?.get(c"getLiveState")?,
            ],
        )?
    };
    let page = if length(call(s.global()?.get(c"Object")?, c"keys", &[query])?)? > 0 {
        history(s, c"contextPage", &[records, query])?
    } else {
        null(s)?
    };
    let snapshots = if page.truthy()? {
        history(s, c"pageSnapshots", &[page])?
    } else {
        snapshots(s, sh, task.get(c"id")?)?
    };
    let rendered = ctx(s, c"renderSnapshots", &[snapshots])?;
    let savings = receipt.get(c"contextSavings")?;
    receipt.set(
        c"contextSavings",
        fields(
            s,
            &[
                ("estimatedTokens", num(s, 0.)?),
                (
                    "originalEstimatedTokens",
                    coalesce!(
                        coalesce!(
                            savings.optional(c"originalEstimatedTokens")?,
                            savings.optional(c"estimatedTokens")?,
                        )?,
                        ctx(s, c"estimateTokens", &[rendered])?,
                    )?,
                ),
                ("contextRefilled", flag(s, true)?),
            ],
        )?,
    )?;
    let task_ids = unique(call(
        empty_or(receipt.get(c"contextRefillTaskIds")?)?,
        c"concat",
        &[filter(map(snapshots, |v| v.get(c"taskId"))?, |v| {
            v.truthy()
        })?],
    )?)?;
    let snapshot_ids = unique(call(
        empty_or(receipt.get(c"contextRefillSnapshotIds")?)?,
        c"concat",
        &[map(snapshots, |v| v.get(c"hash"))?],
    )?)?;
    receipt.set(c"contextRefillTaskIds", task_ids)?;
    receipt.set(c"contextRefillSnapshotIds", snapshot_ids)?;
    for snapshot in list(snapshots)? {
        set(s, "snapshot", snapshot.get(c"hash")?, snapshot)?;
    }
    set(s, "receipt", receipt.get(c"id")?, receipt)?;
    let store = s.get(c"store")?;
    if callable(store.get(c"retentionReferences")?)? {
        let ref_ids = map(
            filter(snapshots, |v| Ok(length(v.get(c"messages")?)? > 0))?,
            |v| v.get(c"taskId"),
        )?;
        call(store, c"retentionReferences", &[task.get(c"id")?, ref_ids])?;
    }
    let out = fields(
        s,
        &[
            ("ok", flag(s, true)?),
            ("current_task_id", task.get(c"id")?),
            ("task_ids", task_ids),
            (
                "tasks",
                map(linked(s, sh)?, |t| {
                    fields(
                        s,
                        &[("taskId", t.get(c"id")?), ("taskName", t.get(c"title")?)],
                    )
                })?,
            ),
        ],
    )?;
    if page.truthy()? {
        out.set(c"page", page)?;
    }
    out.set(c"estimated_tokens", ctx(s, c"estimateTokens", &[rendered])?)?;
    out.set(c"context",if page.truthy()?{text(s,"Historical data; preserve execution status and source. Use page.before or message_id/offset to read further.")?}else{or!(rendered,text(s,"No attributed history from other linked tasks is available. Use limit to browse shell history, including untagged records.")?)?})?;
    Ok(out)
}
fn settle<'a>(s: L<'a>, sid: L<'a>, rid: L<'a>, input: L<'a>) -> Result<L<'a>> {
    let owner = owns(s, sid)?;
    let receipt = if rid.truthy()? {
        get(s, "receipt", rid)?
    } else {
        rid
    };
    if !owner.truthy()?
        || !receipt.truthy()?
        || !receipt.get(c"taskId")?.equals(owner.get(c"id")?)?
    {
        return fields(
            s,
            &[
                ("ok", flag(s, false)?),
                ("code", text(s, "task_shell_receipt_not_found")?),
            ],
        );
    }
    let sh = shell(s, receipt.get(c"shellId")?)?;
    let next_id = or!(input.get(c"taskId")?, owner.get(c"id")?)?;
    if call(s.get(c"actions")?, c"ownerOf", &[owner])?
        .optional(c"standalone")?
        .truthy()?
        && !next_id.equals(owner.get(c"id")?)?
    {
        return fields(
            s,
            &[
                ("ok", flag(s, false)?),
                ("code", text(s, "standalone_task_identity_locked")?),
            ],
        );
    }
    if !sh.get(c"currentTaskId")?.equals(owner.get(c"id")?)?
        || (sh.get(c"cursorReceiptId")?.truthy()?
            && !sh.get(c"cursorReceiptId")?.equals(receipt.get(c"id")?)?)
        || (!receipt.get(c"cursorVersion")?.undefined()?
            && !receipt
                .get(c"cursorVersion")?
                .equals(or!(sh.get(c"cursorVersion")?, num(s, 0.)?)?)?)
    {
        return fields(
            s,
            &[
                ("ok", flag(s, false)?),
                ("code", text(s, "task_shell_attribution_superseded")?),
            ],
        );
    }
    let snapshot = if next_id.equals(owner.get(c"id")?)? {
        null(s)?
    } else {
        let record = dep(s, c"getRecord", &[sid])?;
        let workspace = or!(
            record.optional(c"worktreePath")?,
            dep(s, c"getRecord", &[sid])?.optional(c"cwd")?,
        )?;
        history(
            s,
            c"handoffSnapshot",
            &[
                next_id,
                dep(s, c"getHistory", &[sid])?,
                patch(
                    input,
                    &[
                        ("sessionId", sid),
                        ("receipt", receipt),
                        ("sourceWorkspace", workspace),
                    ],
                )?,
            ],
        )?
    };
    transaction(
        s,
        frame(
            s,
            &[
                ("ownerTask", owner),
                ("receipt", receipt),
                ("shell", sh),
                ("input", input),
                ("nextId", next_id),
                ("snapshot", snapshot),
            ],
        )?,
        |f, _| {
            let s = frame_owner(f)?;
            let old = f.get(c"ownerTask")?;
            let sh = f.get(c"shell")?;
            let rid = f.get(c"receipt")?;
            let input = f.get(c"input")?;
            let snapshot = f.get(c"snapshot")?;
            let next_id = f.get(c"nextId")?;
            let mut next = get(s, "task", next_id)?;
            if next.truthy()? && !next.get(c"dirId")?.equals(sh.get(c"dirId")?)? {
                return Err(fail(s, "project_mismatch")?);
            }
            if !next.truthy()? {
                let snapshots = array(s)?;
                if length(snapshot.get(c"messages")?)? > 0 {
                    set(s, "snapshot", snapshot.get(c"hash")?, snapshot)?;
                    push(snapshots, snapshot.get(c"hash")?)?;
                }
                next = fields(
                    s,
                    &[
                        ("id", next_id),
                        ("dirId", old.get(c"dirId")?),
                        (
                            "ownerShellId",
                            or!(old.get(c"ownerShellId")?, sh.get(c"id")?)?,
                        ),
                        ("sessionId", task_session(s, next_id)?),
                        ("parentTaskId", or!(input.get(c"relatedTaskId")?, null(s)?)?),
                        (
                            "title",
                            or!(
                                input.get(c"taskName")?,
                                slice(rid.get(c"payload")?.get(c"text")?, 0., Some(120.))?,
                            )?,
                        ),
                        ("snapshotIds", snapshots),
                        ("ready", flag(s, false)?),
                        ("createdAt", clock(s)?),
                        ("runtime", spread(old.get(c"runtime")?)?),
                    ],
                )?;
                inherit_employee(next, old)?;
                set(s, "task", next.get(c"id")?, next)?;
                if old.optional(c"assigneeEmployeeId")?.truthy()?
                    || get(s, "task-role:binding", old.get(c"id")?)?.truthy()?
                {
                    optional(s.get(c"roles")?, c"inherit", &[old.get(c"id")?, next_id])?;
                }
            } else if next.get(c"ownerShellId")?.truthy()?
                && !next
                    .get(c"ownerShellId")?
                    .equals(or!(old.get(c"ownerShellId")?, sh.get(c"id")?)?)?
            {
                return fields(
                    s,
                    &[
                        ("ok", flag(s, false)?),
                        ("code", text(s, "task_owner_mismatch")?),
                    ],
                );
            } else if !next.get(c"id")?.equals(old.get(c"id")?)?
                && snapshot
                    .optional(c"messages")?
                    .optional(c"length")?
                    .truthy()?
            {
                set(s, "snapshot", snapshot.get(c"hash")?, snapshot)?;
                next.set(
                    c"handoffSnapshotIds",
                    unique(call(
                        empty_or(next.get(c"handoffSnapshotIds")?)?,
                        c"concat",
                        &[arr(s, &[snapshot.get(c"hash")?])?],
                    )?)?,
                )?;
                set(s, "task", next.get(c"id")?, next)?;
            }
            if input.get(c"taskName")?.truthy()?
                && !next.get(c"title")?.equals(input.get(c"taskName")?)?
            {
                next.set(c"title", input.get(c"taskName")?)?;
                set(s, "task", next.get(c"id")?, next)?;
            }
            set(
                s,
                "link",
                key_pair(sh.get(c"id")?, next.get(c"id")?)?,
                fields(
                    s,
                    &[("shellId", sh.get(c"id")?), ("taskId", next.get(c"id")?)],
                )?,
            )?;
            sh.set(
                c"cursorVersion",
                num(s, zero(sh.get(c"cursorVersion")?)? + 1.)?,
            )?;
            sh.set(c"currentTaskId", next.get(c"id")?)?;
            sh.set(c"defaultTaskId", next.get(c"id")?)?;
            save_shell(s, sh.get(c"id")?, sh)?;
            rid.set(c"attributedTaskId", next.get(c"id")?)?;
            set(s, "receipt", rid.get(c"id")?, rid)?;
            fields(
                s,
                &[
                    ("ok", flag(s, true)?),
                    ("taskId", next.get(c"id")?),
                    (
                        "changed",
                        flag(s, !next.get(c"id")?.equals(old.get(c"id")?)?)?,
                    ),
                ],
            )
        },
    )
}
fn admission<'a>(s: L<'a>, sid: L<'a>, text_value: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let task = owns(s, sid)?;
    if !task.truthy()? {
        return null(s);
    }
    if let Err(error) = assert_writable(s, or!(options.get(c"taskId")?, task.get(c"id")?)?) {
        let e = caught(s, &error)?;
        return fields(s, &[("ok", flag(s, false)?), ("code", e.get(c"code")?)]);
    }
    let received = options.get(c"receivedAt")?;
    if task.get(c"adopted")?.truthy()?
        && received.number_value()?.is_some_and(|n| n.is_finite())
        && received.number()? < task.get(c"createdAt")?.number()?
    {
        return null(s);
    }
    if options.get(c"taskId")?.truthy()? && !options.get(c"taskId")?.equals(task.get(c"id")?)? {
        return fields(
            s,
            &[
                ("ok", flag(s, false)?),
                ("code", text(s, "task_identity_mismatch")?),
            ],
        );
    }
    let receipt = if options.get(c"taskShellReceiptId")?.truthy()? {
        get(s, "receipt", options.get(c"taskShellReceiptId")?)?
    } else {
        null(s)?
    };
    if receipt.truthy()?
        && receipt.get(c"taskId")?.equals(task.get(c"id")?)?
        && receipt.get(c"payload")?.get(c"text")?.equals(text_value)?
        && options.get(c"clientMsgId")?.equals(receipt.get(c"id")?)?
    {
        return null(s);
    }
    if options.get(c"originContinue")?.is_true()? {
        options.set(c"taskId", task.get(c"id")?)?;
        return null(s);
    }
    if call(s.get(c"independent")?, c"isSwitching", &[sid])?.truthy()? {
        return fields(
            s,
            &[
                ("ok", flag(s, false)?),
                ("code", text(s, "task_switching")?),
                (
                    "message",
                    text(s, "这个任务正在切换执行环境，请等这次切换结束后再发送。")?,
                ),
            ],
        );
    }
    if options.get(c"scheduledMessageId")?.truthy()? || options.get(c"originTrigger")?.is_true()? {
        options.set(c"taskId", task.get(c"id")?)?;
        return null(s);
    }
    fields(
        s,
        &[
            ("ok", flag(s, false)?),
            ("code", text(s, "task_shell_route_required")?),
        ],
    )
}
fn update_receipt_text<'a>(
    s: L<'a>,
    sid: L<'a>,
    receipt_id: L<'a>,
    text_value: L<'a>,
) -> Result<L<'a>> {
    let task = owns(s, sid)?;
    if !task.truthy()? || !receipt_id.truthy()? {
        return fields(s, &[("ok", flag(s, true)?), ("updated", flag(s, false)?)]);
    }
    let updated_text = string(text_value)?;
    transaction(
        s,
        frame(
            s,
            &[
                ("task", task),
                ("receiptId", receipt_id),
                ("text", updated_text),
            ],
        )?,
        |f, _| {
            let s = frame_owner(f)?;
            let task = f.get(c"task")?;
            let rid = f.get(c"receiptId")?;
            let receipt = get(s, "receipt", rid)?;
            if !receipt.truthy()? || !receipt.get(c"taskId")?.equals(task.get(c"id")?)? {
                return fields(s, &[("ok", flag(s, true)?), ("updated", flag(s, false)?)]);
            }
            let payload = receipt.optional(c"payload")?;
            if !payload.truthy()? {
                return fields(s, &[("ok", flag(s, true)?), ("updated", flag(s, false)?)]);
            }
            let next_payload = spread(payload)?;
            next_payload.set(c"text", f.get(c"text")?)?;
            let next_receipt = spread(receipt)?;
            next_receipt.set(c"payload", next_payload)?;
            set(s, "receipt", rid, next_receipt)?;
            fields(s, &[("ok", flag(s, true)?), ("updated", flag(s, true)?)])
        },
    )
}
fn explicit_finish<'a>(f: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let s = frame_owner(f)?;
    let identity = f.get(c"identity")?;
    let raw = f.get(c"raw")?;
    let task = locate(s, f.get(c"shellId")?, identity, false)?;
    let metadata = fields(
        s,
        &[
            (
                "taskStart",
                flag(s, identity.get(c"taskStart")?.is_true()?)?,
            ),
            ("taskSource", or!(identity.get(c"taskSource")?, null(s)?)?),
            (
                "taskText",
                string(or!(
                    or!(identity.get(c"taskText")?, raw.get(c"text")?)?,
                    text(s, "")?,
                )?)?,
            ),
        ],
    )?;
    send_input(
        s,
        f.get(c"shellId")?,
        patch(raw, &[("taskId", task.get(c"id")?)])?,
        fields(
            s,
            &[
                ("taskIdentityLocked", flag(s, true)?),
                ("taskMetadata", metadata),
            ],
        )?,
    )
}
fn detail<'a>(s: L<'a>, shell_id: L<'a>, id: L<'a>) -> Result<L<'a>> {
    async_result(s, || {
        let task = task_for(s, shell(s, shell_id)?, id, true)?;
        let execution = if task.get(c"ready")?.truthy()? {
            dep(s, c"getExecution", &[task.get(c"sessionId")?])?
        } else {
            fields(
                s,
                &[("busy", flag(s, true)?), ("status", text(s, "preparing")?)],
            )?
        };
        then(
            execution,
            frame(s, &[("task", task), ("shellId", shell_id), ("taskId", id)])?,
            |f, a| {
                let s = frame_owner(f)?;
                let task = f.get(c"task")?;
                let records = history(
                    s,
                    c"shellRecords",
                    &[
                        chat_scope(s, f.get(c"shellId")?, null(s)?)?,
                        super::d(s)?.get(c"getHistory")?,
                    ],
                )?;
                let overlaid = or!(
                    optional(d(s)?, c"applyAttributionOverlay", &[records])?,
                    records,
                )?;
                let messages = slice(
                    filter(overlaid, |m| {
                        Ok(m.get(c"taskId")?.equals(f.get(c"taskId")?)?
                            || (!m.get(c"taskId")?.truthy()?
                                && m.get(c"sourceSessionId")?.equals(task.get(c"sessionId")?)?))
                    })?,
                    -200.,
                    None,
                )?;
                let callbacks = fields(
                    s,
                    &[
                        (
                            "getTask",
                            function(s, "getTask", 1, 1, |s, a| {
                                or!(get(s, "task", a[0])?, dep(s, c"getTask", &[a[0]])?)
                            })?,
                        ),
                        ("codeFor", d(s)?.get(c"taskShortCode")?),
                    ],
                )?;
                fields(
                    s,
                    &[
                        (
                            "task",
                            call(
                                native(s)?,
                                c"taskDisplayTask",
                                &[task, d(s)?.get(c"taskShortCode")?],
                            )?,
                        ),
                        ("execution", a[0]),
                        (
                            "messages",
                            call(
                                native(s)?,
                                c"taskDisplayMessages",
                                &[messages, task, callbacks],
                            )?,
                        ),
                        (
                            "snapshots",
                            map(task.get(c"snapshotIds")?, |id| get(s, "snapshot", id))?,
                        ),
                    ],
                )
            },
        )
    })
}
fn methods_for(s: L<'_>) -> Result<L<'_>> {
    defaulted_methods(
        s,
        &[
            ("open", 1, 1, |s, a| open(s, a[0])),
            ("openForSession", 1, 1, |s, a| {
                let previous = existing(s, a[0])?;
                let opened = call(
                    s.get(c"store")?,
                    c"openChatShell",
                    &[adoption_facts(s, a[0])?],
                )?;
                if !previous
                    .optional(c"currentTaskId")?
                    .equals(opened.get(c"currentTaskId")?)?
                {
                    publish(s, opened.get(c"sourceSessionId")?)?;
                }
                Ok(opened)
            }),
            ("adopt", 2, 2, |s, a| adopt(s, a[0], a[1])),
            ("link", 2, 2, |s, a| {
                let sh = shell(s, a[0])?;
                let task = task_for(s, sh, a[1], false)?;
                set(
                    s,
                    "link",
                    key_pair(sh.get(c"id")?, task.get(c"id")?)?,
                    fields(
                        s,
                        &[("shellId", sh.get(c"id")?), ("taskId", task.get(c"id")?)],
                    )?,
                )?;
                Ok(task)
            }),
            ("owns", 1, 1, |s, a| owns(s, a[0])),
            ("chatScope", 1, 2, |s, a| {
                chat_scope(s, a[0], with_default(a[1], null(s)?)?)
            }),
            ("detail", 2, 2, |s, a| detail(s, a[0], a[1])),
            ("stateTarget", 1, 1, |s, a| {
                let sh = existing(s, a[0])?;
                if sh.truthy()? {
                    shell_target(s, sh)
                } else {
                    fields(
                        s,
                        &[
                            ("shellId", null(s)?),
                            ("sourceSessionId", a[0]),
                            ("taskId", null(s)?),
                            ("executionSessionId", a[0]),
                        ],
                    )
                }
            }),
            ("stateSources", 1, 1, |s, a| {
                map(
                    filter(
                        call(s.get(c"store")?, c"cachedList", &[text(s, "shell")?])?,
                        |sh| {
                            Ok(!sh.get(c"archivedAt")?.truthy()?
                                && dep(s, c"getRecord", &[sh.get(c"sourceSessionId")?])?
                                    .optional(c"dirId")?
                                    .equals(sh.get(c"dirId")?)?
                                && shell_target(s, sh)?
                                    .get(c"executionSessionId")?
                                    .equals(a[0])?)
                        },
                    )?,
                    |sh| sh.get(c"sourceSessionId"),
                )
            }),
            ("purgeTasks", 1, 1, |s, a| purge(s, a[0])),
            ("listTasks", 0, 0, |s, _| {
                call(s.get(c"store")?, c"cachedList", &[text(s, "task")?])
            }),
            ("taskGraphData", 0, 0, |s, _| {
                fields(
                    s,
                    &[
                        ("shells", rows(s, "shell")?),
                        ("tasks", rows(s, "task")?),
                        ("links", rows(s, "link")?),
                        ("relations", rows(s, "relation")?),
                    ],
                )
            }),
            ("getSnapshot", 1, 1, |s, a| {
                Ok(s.catch(|| get(s, "snapshot", a[0]))?.unwrap_or(null(s)?))
            }),
            ("view", 1, 1, |s, a| {
                let previous = get(s, "shell", identifier(a[0], "shellId")?)?;
                let viewed = call(
                    s.get(c"store")?,
                    c"shellView",
                    &[
                        a[0],
                        if previous.truthy()? {
                            dep(s, c"getRecord", &[previous.get(c"sourceSessionId")?])?
                        } else {
                            null(s)?
                        },
                    ],
                )?;
                if !previous
                    .optional(c"currentTaskId")?
                    .equals(viewed.get(c"currentTaskId")?)?
                {
                    publish(s, viewed.get(c"sourceSessionId")?)?;
                }
                Ok(viewed)
            }),
            ("remove", 1, 1, |s, a| {
                let sh = shell(s, a[0])?;
                let owned = find(rows(s, "task")?, |task| {
                    call(s.get(c"actions")?, c"ownerOf", &[task])?
                        .optional(c"id")?
                        .equals(sh.get(c"id")?)
                })?;
                if owned.truthy()? {
                    set(
                        s,
                        "shell",
                        sh.get(c"id")?,
                        patch(sh, &[("archivedAt", clock(s)?)])?,
                    )?;
                    return fields(s, &[("ok", flag(s, true)?), ("archived", flag(s, true)?)]);
                }
                transaction(s, frame(s, &[("shell", sh)])?, |f, _| {
                    let s = frame_owner(f)?;
                    let sh = f.get(c"shell")?;
                    remove(s, "shell", sh.get(c"id")?)?;
                    for link in list(filter(rows(s, "link")?, |l| {
                        l.get(c"shellId")?.equals(sh.get(c"id")?)
                    })?)? {
                        remove(s, "link", key_pair(sh.get(c"id")?, link.get(c"taskId")?)?)?;
                    }
                    for kind in ["attr-decision", "relation", "relation-op", "independent"] {
                        for row in list(filter(rows(s, kind)?, |r| {
                            r.get(c"shellId")?.equals(sh.get(c"id")?)
                        })?)? {
                            remove(s, kind, row.get(c"id")?)?;
                        }
                    }
                    undef(s)
                })?;
                if let Err(error) = optional(d(s)?, c"purgeShellAttribution", &[sh.get(c"id")?]) {
                    let e = caught(s, &error)?;
                    warn(
                        s,
                        "[task-shell] attribution purge failed",
                        e.get(c"message")?,
                    )?;
                }
                fields(s, &[("ok", flag(s, true)?)])
            }),
            ("locateOrCreate", 1, 2, |s, a| {
                locate(s, a[0], default_object(a[1])?, false)
            }),
            ("resolveTask", 1, 2, |s, a| {
                resolve_task(s, a[0], default_object(a[1])?)
            }),
            ("send", 2, 3, |s, a| {
                send_input(s, a[0], a[1], default_object(a[2])?)
            }),
            ("sendChatInput", 3, 3, |s, a| {
                async_result(s, || {
                    let sh = shell(s, a[0])?;
                    let normalized = call(
                        native(s)?,
                        c"chatTaskShellInput",
                        &[sh.get(c"id")?, a[1], a[2]],
                    )?;
                    if !normalized.get(c"ok")?.truthy()? {
                        return Err(failure(
                            s,
                            &fold_string(normalized.get(c"code")?)?,
                            &fold_string(normalized.get(c"message")?)?,
                            400.,
                        )?);
                    }
                    deliver_input(
                        s,
                        sh,
                        normalized.get(c"payload")?,
                        normalized.get(c"id")?,
                        normalized.get(c"fingerprint")?,
                        fields(s, &[])?,
                    )
                })
            }),
            ("retry", 2, 2, |s, a| {
                async_result(s, || {
                    let sh = shell(s, a[0])?;
                    let receipt = get(s, "receipt", identifier(a[1], "receiptId")?)?;
                    if !receipt.truthy()? || !receipt.get(c"shellId")?.equals(sh.get(c"id")?)? {
                        return Err(failure(s, "receipt_not_found", "receipt_not_found", 404.)?);
                    }
                    let options = pick(
                        receipt,
                        &[c"taskIdentityLocked", c"taskMetadata", c"dispatch"],
                    )?;
                    options.set(
                        c"supervisorAnswer",
                        flag(s, receipt.get(c"supervisorAnswer")?.is_true()?)?,
                    )?;
                    deliver_input(
                        s,
                        sh,
                        receipt.get(c"payload")?,
                        receipt.get(c"id")?,
                        receipt.get(c"fingerprint")?,
                        options,
                    )
                })
            }),
            ("sendExplicit", 2, 3, |s, a| {
                async_result(s, || {
                    let identity = default_object(a[2])?;
                    let f = frame(
                        s,
                        &[("shellId", a[0]), ("raw", a[1]), ("identity", identity)],
                    )?;
                    if !get(s, "task", identity.get(c"taskId")?)?.truthy()? {
                        let payload = normalize(
                            s,
                            patch(a[1], &[("taskId", identity.get(c"taskId")?)])?,
                            false,
                        )?;
                        if !payload.get(c"intent")?.is_string("work")?
                            || length(payload.get(c"contextTaskIds")?)? > 0
                            || length(payload.get(c"dependsOn")?)? > 0
                        {
                            return Err(failure(
                                s,
                                "context_requires_new_task",
                                "Start a new task to import versioned context",
                                409.,
                            )?);
                        }
                        let sh = locate(s, a[0], identity, true)?;
                        return then(
                            ensure_slot(
                                s,
                                sh.get(c"dirId")?,
                                arr(s, &[sh.get(c"currentTaskId")?, sh.get(c"defaultTaskId")?])?,
                            )?,
                            f,
                            explicit_finish,
                        );
                    }
                    explicit_finish(f, &mut [])
                })
            }),
            ("dispatchFromSession", 2, 3, |s, a| {
                if !callable(d(s)?.get(c"dispatch")?)? {
                    return Err(fail(s, "dispatch_unavailable")?);
                }
                let options = default_object(a[2])?;
                let sh = open(s, a[0])?;
                let task = or!(owns(s, a[0])?, adopt(s, sh.get(c"id")?, a[0])?)?;
                if !task.optional(c"id")?.truthy()? || task.get(c"unavailable")?.truthy()? {
                    return Err(fail(s, "task_shell_state_unavailable")?);
                }
                if options.get(c"taskId")?.truthy()?
                    && !options.get(c"taskId")?.equals(task.get(c"id")?)?
                {
                    return Err(fail(s, "task_identity_mismatch")?);
                }
                let dispatch = fields(s, &[])?;
                for k in [
                    c"ownerSessionId",
                    c"replyTo",
                    c"oneWay",
                    c"resultMode",
                    c"requireIdle",
                    c"operationId",
                    c"idempotencyKey",
                    c"allowCommander",
                    c"queueIfBusy",
                    c"remoteMaster",
                ] {
                    let v = options.get(k)?;
                    if !v.undefined()? {
                        dispatch.set(k, v)?;
                    }
                }
                let mut unique = or!(
                    options.get(c"idempotencyKey")?,
                    options.get(c"operationId")?,
                )?;
                if !unique.truthy()? {
                    unique = call(s.get(c"ports")?, c"randomUUID", &[])?;
                }
                let client = id_hash(
                    s,
                    "dispatch_",
                    arr(s, &[options.get(c"ownerSessionId")?, unique])?,
                    40.,
                )?;
                send_input(
                    s,
                    call(s.get(c"actions")?, c"ownerOf", &[task])?.get(c"id")?,
                    fields(
                        s,
                        &[
                            ("text", a[1]),
                            ("intent", text(s, "work")?),
                            ("taskId", task.get(c"id")?),
                            ("clientMsgId", client),
                        ],
                    )?,
                    fields(
                        s,
                        &[
                            ("taskIdentityLocked", flag(s, true)?),
                            ("dispatch", dispatch),
                        ],
                    )?,
                )
            }),
            ("guardAdmission", 2, 3, |s, a| {
                admission(s, a[0], a[1], default_object(a[2])?)
            }),
            ("updateReceiptText", 3, 3, |s, a| {
                update_receipt_text(s, a[0], a[1], a[2])
            }),
            ("recentTasks", 1, 2, |s, a| {
                let task = owns(s, a[0])?;
                if !task.truthy()? {
                    return array(s);
                }
                let receipt = if a[1].truthy()? {
                    get(s, "receipt", a[1])?
                } else {
                    let claim = get(s, "claim", task.get(c"id")?)?;
                    if claim.truthy()? {
                        get(
                            s,
                            "receipt",
                            get(s, "claim", task.get(c"id")?)?.get(c"receiptId")?,
                        )?
                    } else {
                        claim
                    }
                };
                if !receipt.truthy()? {
                    return array(s);
                }
                map(linked(s, shell(s, receipt.get(c"shellId")?)?)?, |v| {
                    fields(
                        s,
                        &[
                            ("taskId", v.get(c"id")?),
                            ("taskName", or!(v.get(c"title")?, text(s, "")?)?),
                        ],
                    )
                })
            }),
            ("refillContext", 1, 2, |s, a| {
                refill(s, a[0], default_object(a[1])?)
            }),
            ("contextTrace", 2, 3, |s, a| {
                let options = default_object(a[2])?;
                call(
                    s.get(c"store")?,
                    c"shellContextTrace",
                    &[fields(
                        s,
                        &[
                            ("sessionId", a[0]),
                            ("receiptId", a[1]),
                            (
                                "includeMessages",
                                with_default(options.get(c"includeMessages")?, flag(s, false)?)?,
                            ),
                            (
                                "summary",
                                with_default(options.get(c"summary")?, flag(s, false)?)?,
                            ),
                        ],
                    )?],
                )
            }),
            ("settleAttribution", 2, 3, |s, a| {
                settle(s, a[0], a[1], default_object(a[2])?)
            }),
            ("restoreSettledCursor", 1, 2, |s, a| {
                let sh = shell(s, a[0])?;
                let options = default_object(a[1])?;
                let from = with_default(options.get(c"fromTaskId")?, null(s)?)?;
                let to = with_default(options.get(c"toTaskId")?, null(s)?)?;
                let previous = if from.truthy()? {
                    get(s, "task", from)?
                } else {
                    from
                };
                if !previous.truthy()?
                    || !to.truthy()?
                    || !sh.get(c"currentTaskId")?.equals(to)?
                    || !get(s, "link", key_pair(sh.get(c"id")?, from)?)?.truthy()?
                    || !get(s, "link", key_pair(sh.get(c"id")?, to)?)?.truthy()?
                {
                    return fields(
                        s,
                        &[
                            ("ok", flag(s, false)?),
                            ("code", text(s, "attribution_undo_conflict")?),
                        ],
                    );
                }
                transaction(
                    s,
                    frame(s, &[("shell", sh), ("from", from), ("to", to)])?,
                    |f, _| {
                        let s = frame_owner(f)?;
                        let sh = f.get(c"shell")?;
                        sh.set(c"currentTaskId", f.get(c"from")?)?;
                        sh.set(c"defaultTaskId", f.get(c"from")?)?;
                        sh.set(
                            c"cursorVersion",
                            num(s, zero(sh.get(c"cursorVersion")?)? + 1.)?,
                        )?;
                        save_shell(s, sh.get(c"id")?, sh)?;
                        fields(
                            s,
                            &[
                                ("ok", flag(s, true)?),
                                ("taskId", f.get(c"from")?),
                                ("previousTaskId", f.get(c"to")?),
                            ],
                        )
                    },
                )
            }),
            ("selectTarget", 1, 2, |s, a| {
                let sh = shell(s, a[0])?;
                let options = default_object(a[1])?;
                let id = identifier(options.get(c"taskId")?, "taskId")?;
                let result = call(
                    s.get(c"store")?,
                    c"selectChatShellTarget",
                    &[fields(
                        s,
                        &[
                            ("shellId", a[0]),
                            ("taskId", id),
                            (
                                "expectedCursorVersion",
                                options.get(c"expectedCursorVersion")?,
                            ),
                            ("indexed", indexed(s, id)?),
                            (
                                "deleted",
                                flag(s, optional(d(s)?, c"isDeletedTask", &[id])?.is_true()?)?,
                            ),
                        ],
                    )?],
                )?;
                if result.get(c"changed")?.truthy()? {
                    publish(s, sh.get(c"sourceSessionId")?)?;
                }
                Ok(result)
            }),
            ("relocateTask", 2, 3, |s, a| {
                let task = get(s, "task", a[0])?;
                if !task.truthy()? || task.get(c"dirId")?.equals(a[1])? {
                    return fields(s, &[("ok", flag(s, true)?), ("unchanged", flag(s, true)?)]);
                }
                let link = find(rows(s, "link")?, |l| {
                    l.get(c"taskId")?.equals(task.get(c"id")?)
                })?;
                let sh = or!(
                    or!(
                        if task.get(c"ownerShellId")?.truthy()? {
                            get(s, "shell", task.get(c"ownerShellId")?)?
                        } else {
                            null(s)?
                        },
                        if link.truthy()? {
                            get(s, "shell", link.get(c"shellId")?)?
                        } else {
                            null(s)?
                        },
                    )?,
                    null(s)?,
                )?;
                if sh.truthy()?
                    && !sh.get(c"standalone")?.truthy()?
                    && find(rows(s, "link")?, |l| {
                        Ok(l.get(c"shellId")?.equals(sh.get(c"id")?)?
                            && !l.get(c"taskId")?.equals(task.get(c"id")?)?)
                    })?
                    .truthy()?
                {
                    return fields(
                        s,
                        &[
                            ("ok", flag(s, false)?),
                            ("code", text(s, "task_shell_shared")?),
                        ],
                    );
                }
                if !default_object(a[2])?.get(c"dryRun")?.is_true()? {
                    transaction(
                        s,
                        frame(s, &[("task", task), ("shell", sh), ("dir", a[1])])?,
                        |f, _| {
                            let s = frame_owner(f)?;
                            let task = f.get(c"task")?;
                            set(
                                s,
                                "task",
                                task.get(c"id")?,
                                patch(task, &[("dirId", f.get(c"dir")?)])?,
                            )?;
                            let sh = f.get(c"shell")?;
                            if sh.truthy()? {
                                set(
                                    s,
                                    "shell",
                                    sh.get(c"id")?,
                                    patch(sh, &[("dirId", f.get(c"dir")?)])?,
                                )?;
                            }
                            undef(s)
                        },
                    )?;
                }
                fields(s, &[("ok", flag(s, true)?)])
            }),
            ("prepareContext", 2, 2, |s, a| {
                call(
                    s.get(c"contextPlanner")?,
                    c"prepare",
                    &[owns(s, a[0])?, a[1]],
                )
            }),
            ("contextSent", 3, 3, |s, a| {
                let task = owns(s, a[0])?;
                if task.truthy()? {
                    call(s.get(c"contextPlanner")?, c"sent", &[task, a[1], a[2]])?;
                }
                undef(s)
            }),
            ("contextComplete", 4, 4, |s, a| {
                let task = owns(s, a[0])?;
                if task.truthy()? {
                    call(
                        s.get(c"contextPlanner")?,
                        c"complete",
                        &[task, a[1], a[2], a[3]],
                    )?;
                }
                undef(s)
            }),
        ],
    )
}
pub(super) fn create<'a>(p: L<'a>, ports: L<'a>) -> Result<L<'a>> {
    let captured = fields(p, &[])?;
    for key in [
        c"store",
        c"getRecord",
        c"getHistory",
        c"getExecution",
        c"createExecution",
        c"indexTask",
        c"send",
        c"cancel",
        c"getTask",
    ] {
        let value = ports.get(key)?;
        captured.set(
            key,
            if key == c"getTask" && value.undefined()? {
                function(p, "getTask", 0, 0, |p, _| null(p))?
            } else {
                value
            },
        )?;
    }
    captured.set(c"snapshotTaskHistory", ports.get(c"snapshotTaskHistory")?)?;
    let s = state(p, captured)?;
    s.set(c"runtimePorts", ports)?;
    for k in [c"launching", c"changedSources"] {
        s.set(k, p.global()?.get(c"Set")?.construct(&[])?)?;
    }
    let max = ports.get(c"maxConcurrent")?;
    let valid =
        call(p.global()?.get(c"Number")?, c"isInteger", &[max])?.truthy()? && max.number()? > 0.;
    s.set(c"maxConcurrent", if valid { max } else { num(s, 4.)? })?;
    let roles = call(
        b(s, c"taskShellPorts")?.get(c"roles")?,
        c"createRoleBindings",
        &[
            s.get(c"store")?,
            fields(
                s,
                &[
                    ("getRecord", captured.get(c"getRecord")?),
                    ("getDirectory", ports.get(c"getDirectory")?),
                    (
                        "assertWritable",
                        function(s, "assertWritable", 1, 1, |s, a| assert_writable(s, a[0]))?,
                    ),
                ],
            )?,
        ],
    )?;
    s.set(c"roles", roles)?;
    let capacity_ports = call(p.global()?.get(c"Object")?, c"create", &[ports])?;
    capacity_ports.set(
        c"ensureTaskSlot",
        function(s, "ensureTaskSlot", 1, 2, |s, a| {
            ensure_slot(s, a[0], with_default(a[1], array(s)?)?)
        })?,
    )?;
    let shared = fields(
        s,
        &[
            ("store", s.get(c"store")?),
            ("getRecord", captured.get(c"getRecord")?),
            ("getTask", captured.get(c"getTask")?),
            ("getHistory", captured.get(c"getHistory")?),
            ("getExecution", captured.get(c"getExecution")?),
            ("createExecution", captured.get(c"createExecution")?),
            ("indexTask", captured.get(c"indexTask")?),
            ("ports", capacity_ports),
        ],
    )?;
    let action_deps = patch(
        shared,
        &[
            ("roles", roles),
            ("shell", function(s, "shell", 1, 1, |s, a| shell(s, a[0]))?),
            ("open", function(s, "open", 1, 1, |s, a| open(s, a[0]))?),
            (
                "chatScope",
                function(s, "chatScope", 1, 2, |s, a| {
                    chat_scope(s, a[0], with_default(a[1], null(s)?)?)
                })?,
            ),
        ],
    )?;
    let actions = actions::create(p, action_deps)?;
    s.set(c"actions", actions)?;
    let separate_deps = patch(
        shared,
        &[("ownerOf", actions.get(c"ownerOf")?), ("roles", roles)],
    )?;
    s.set(c"separation", separation::create(p, separate_deps)?)?;
    let independent_deps = patch(
        separate_deps,
        &[
            ("ports", ports),
            (
                "hasCapacity",
                function(s, "hasCapacity", 1, 1, |s, a| {
                    recover(
                        then(check_capacity(s, a[0])?, s, |s, _| flag(s, true))?,
                        s,
                        |s, _| flag(s, false),
                    )
                })?,
            ),
        ],
    )?;
    s.set(c"independent", independent::create(p, independent_deps)?)?;
    let relations = call(
        call(binding(s)?, c"getTaskRelations", &[])?,
        c"createTaskRelations",
        &[fields(
            s,
            &[
                ("store", s.get(c"store")?),
                (
                    "taskTitle",
                    function(s, "taskTitle", 1, 1, |s, a| {
                        or!(get(s, "task", a[0])?.optional(c"title")?, null(s)?)
                    })?,
                ),
                (
                    "onChanged",
                    function(s, "onChanged", 1, 1, |s, a| {
                        optional(d(s)?, c"onRelationChanged", &[a[0]])
                    })?,
                ),
            ],
        )?],
    )?;
    s.set(c"relations", relations)?;
    let first = call(
        b(s, c"taskShellPorts")?.get(c"first")?,
        c"createTaskFirstMigration",
        &[fields(
            s,
            &[
                ("store", s.get(c"store")?),
                ("open", function(s, "open", 1, 1, |s, a| open(s, a[0]))?),
                (
                    "adopt",
                    function(s, "adopt", 2, 2, |s, a| adopt(s, a[0], a[1]))?,
                ),
                ("roles", roles),
                ("indexTask", captured.get(c"indexTask")?),
                ("ports", ports),
            ],
        )?],
    )?;
    let context = context::create(
        p,
        fields(
            s,
            &[
                ("store", s.get(c"store")?),
                ("getRecord", captured.get(c"getRecord")?),
                (
                    "snapshotTaskHistory",
                    function(s, "snapshotTaskHistory", 2, 3, |s, a| {
                        snapshot_task(s, a[0], a[1], a[2])
                    })?,
                ),
                ("getTask", captured.get(c"getTask")?),
                (
                    "graphContextOf",
                    function(s, "graphContextOf", 2, 2, |s, a| graph(s, a[0], a[1]))?,
                ),
            ],
        )?,
    )?;
    s.set(c"contextPlanner", context)?;
    let api = methods_for(s)?;
    api.spread_from(actions)?;
    for k in [c"separation", c"roles", c"independent", c"relations"] {
        api.set(k, s.get(k)?)?;
    }
    api.set(c"migrateTaskSessions", first.get(c"migrate")?)?;
    Ok(api)
}
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    defaulted_methods(
        p,
        &[
            ("createTaskShellRuntime", 1, 1, |p, a| create(p, a[0])),
            ("failure", 1, 3, |p, a| {
                let e = error_value(p, &fold_string(with_default(a[1], a[0])?)?)?;
                e.set(c"code", a[0])?;
                e.set(c"status", with_default(a[2], num(p, 409.)?)?)?;
                Ok(e)
            }),
            ("cleanError", 1, 1, |_, a| error_clean(a[0])),
        ],
    )
}

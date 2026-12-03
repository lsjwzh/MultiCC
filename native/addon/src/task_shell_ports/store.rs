use super::*;

fn run<'a>(f: L<'a>, command: L<'a>) -> Result<L<'a>> {
    match call(f.get(c"nativeStore")?, c"run", &[stringify(command)?]).and_then(parse) {
        Ok(value) => Ok(value),
        Err(error) => {
            let error = error_value(f, error)?;
            let error = call(f.get(c"ports")?, c"nativeCode", &[error])?;
            Err(error.throw_error())
        }
    }
}
fn command<'a>(f: L<'a>, command: L<'a>) -> Result<L<'a>> {
    match run(f, command) {
        Ok(value) => Ok(value),
        Err(error) => {
            let e = error_value(f, error)?;
            let message = e.get(c"message")?;
            if !call(message, c"startsWith", &[text(f, "TASK_RULE:")?])?.truthy()? {
                return Err(e.throw_error());
            }
            let detail = parse(slice(message, 10., None)?)?;
            let e = f
                .global()?
                .get(c"Error")?
                .construct(&[detail.get(c"message")?])?;
            e.set(c"code", detail.get(c"code")?)?;
            e.set(c"status", detail.get(c"status")?)?;
            Err(e.throw_error())
        }
    }
}
fn projection<'a>(f: L<'a>, input: L<'a>) -> Result<L<'a>> {
    let view = command(f, input)?;
    let receipts = array(f)?;
    view.get(c"receipts")?.for_each(|row| {
        let out = fields(
            f,
            &[
                ("id", undef(f)?),
                ("clientMsgId", undef(f)?),
                ("taskId", undef(f)?),
                ("intent", undef(f)?),
                ("status", undef(f)?),
                ("error", null(f)?),
                ("contextSavings", null(f)?),
            ],
        )?;
        call(f.global()?.get(c"Object")?, c"assign", &[out, row])?;
        push(receipts, out)
    })?;
    view.assign(c"receipts", receipts)?;
    let tasks = array(f)?;
    view.get(c"availableTasks")?.for_each(|row| {
        let out = fields(f, &[("id", undef(f)?), ("title", undef(f)?)])?;
        call(f.global()?.get(c"Object")?, c"assign", &[out, row])?;
        push(tasks, out)
    })?;
    view.assign(c"availableTasks", tasks)?;
    Ok(view)
}
fn cached<'a>(f: L<'a>, shape: &str, kind: L<'a>) -> Result<L<'a>> {
    let key = text(f, &format!("{shape}:{}", strval(kind)?))?;
    let mirrors = f.get(c"mirrors")?;
    let held = call(mirrors, c"get", &[key])?;
    let reply = run(
        f,
        fields(
            f,
            &[
                ("op", text(f, "cached")?),
                ("shape", text(f, shape)?),
                ("kind", kind),
                ("token", held.optional(c"token")?),
            ],
        )?,
    )?;
    if reply.get(c"rows")?.truthy()? {
        call(
            mirrors,
            c"set",
            &[
                key,
                fields(
                    f,
                    &[
                        ("token", reply.get(c"token")?),
                        ("rows", reply.get(c"rows")?),
                    ],
                )?,
            ],
        )?;
    }
    call(mirrors, c"get", &[key])
}
fn warm_next<'a>(frame: L<'a>, reply: L<'a>) -> Result<L<'a>> {
    let f = frame.get(c"owner")?;
    let mirrors = f.get(c"mirrors")?;
    if reply.truthy()? {
        let reply = parse(reply)?;
        if reply.get(c"rows")?.truthy()?
            && call(mirrors, c"get", &[frame.get(c"key")?])?.equals(frame.get(c"held")?)?
        {
            call(
                mirrors,
                c"set",
                &[
                    frame.get(c"key")?,
                    fields(
                        f,
                        &[
                            ("token", reply.get(c"token")?),
                            ("rows", reply.get(c"rows")?),
                        ],
                    )?,
                ],
            )?;
        }
    }
    let index = frame.get(c"index")?.number()?;
    if index >= 2. {
        return undef(f);
    }
    let indexed = index == 1.;
    let key = text(
        f,
        if indexed {
            "entries:task-first:indexed"
        } else {
            "rows:task"
        },
    )?;
    let held = call(mirrors, c"get", &[key])?;
    frame.set(c"held", held)?;
    frame.set(c"key", key)?;
    frame.set(c"index", num(f, index + 1.)?)?;
    then(
        invoke(
            f.get(c"nativeStore")?,
            c"migrationRowsAsync",
            &[flag(f, indexed)?, held.optional(c"token")?],
        )?,
        frame,
        warm_next,
    )
}
fn create<'a>(p: L<'a>, file: L<'a>) -> Result<L<'a>> {
    let addon = native(p)?;
    if !call(addon, c"taskStoreProtocolVersion", &[])?.is_number(1.)?
        || !callable(addon.get(c"RustTaskStore")?)?
    {
        return Err(napi::Error::from_reason(
            "任务仓储 Rust 接口不可用，请构建当前原生模块后手动重启",
        ));
    }
    let f = fields(
        p,
        &[
            ("ports", p),
            (
                "nativeStore",
                addon.get(c"RustTaskStore")?.construct(&[file])?,
            ),
            ("mirrors", map(p)?),
        ],
    )?;
    let migration = run(f, fields(f, &[("op", text(f, "migration")?)])?)?;
    if migration.optional(c"stats")?.optional(c"rows")?.truthy()? {
        call(
            p.global()?.get(c"console")?,
            c"info",
            &[text(p, "[multicc] 任务仓储已升级到 v2")?, migration],
        )?;
    }
    let api = fields(f, &[("backend", text(f, "rust")?)])?;
    // Explicit descriptors preserve public arity/defaults and command field order.
    for (name, arity, keys, rules, project) in [
        ("get", 2, vec!["kind", "id"], false, false),
        ("list", 1, vec!["kind"], false, false),
        ("entries", 1, vec!["kind"], false, false),
        ("remove", 2, vec!["kind", "id"], false, false),
        ("purgeTaskRefs", 2, vec!["kinds", "ids"], false, false),
        ("epoch", 1, vec!["kinds"], false, false),
        ("taskBySession", 1, vec!["id"], false, false),
        ("linkByTask", 1, vec!["id"], false, false),
        ("writerLeaseList", 1, vec!["workspaceId"], false, false),
        (
            "writerLeaseAssertEmpty",
            1,
            vec!["workspaceId"],
            false,
            false,
        ),
        ("contextCommitted", 2, vec!["taskId", "id"], false, false),
        ("retentionStart", 0, vec![], false, false),
        ("retentionActivity", 1, vec!["id"], false, false),
        ("retentionVisit", 1, vec!["id"], false, false),
        (
            "retentionReferences",
            2,
            vec!["taskId", "ids"],
            false,
            false,
        ),
        (
            "contextTrace",
            1,
            vec!["id", "includeMessages"],
            false,
            false,
        ),
        ("receiptsForShell", 1, vec!["id", "limit"], false, false),
        ("shellView", 2, vec!["id", "record"], true, true),
    ] {
        let count = keys.len();
        let fun = function(f, name, arity, count, move |f, a| {
            if name == "contextTrace" {
                a[1] = default(a[1], flag(f, false)?)?;
            }
            if name == "receiptsForShell" {
                a[1] = default(a[1], num(f, 100.)?)?;
            }
            let input = fields(f, &[("op", text(f, name)?)])?;
            for (key, value) in keys.iter().zip(a.iter()) {
                input.set_key(text(f, key)?, *value)?;
            }
            if project {
                projection(f, input)
            } else if rules {
                command(f, input)
            } else {
                run(f, input)
            }
        })?;
        api.set_key(text(f, name)?, fun)?;
    }
    for (name, rules, project) in [
        ("rule", true, false),
        ("registerChatShell", true, false),
        ("adoptChatShell", true, false),
        ("openChatShell", true, true),
        ("selectChatShellTarget", true, false),
        ("shellContextTrace", true, false),
        ("finalizeStoppedDelivery", false, false),
        ("finalizeDelivery", false, false),
        ("deliveryEvidenceSummary", false, false),
        ("deliveryLatestPublishedMerge", false, false),
        ("writerFenceActivity", false, false),
        ("writerFenceSnapshot", false, false),
        ("writerFenceRelease", false, false),
        ("writerLeaseAcquire", false, false),
        ("writerLeaseRelease", false, false),
        ("writerLeaseAnnotatePid", false, false),
        ("workspaceAvailable", false, false),
        ("workspaceAcquire", false, false),
        ("workspaceTransition", false, false),
    ] {
        api.set_key(
            text(f, name)?,
            function(f, name, 1, 1, move |f, a| {
                let input = spread(a[0])?;
                input.set(c"op", text(f, name)?)?;
                if project {
                    projection(f, input)
                } else if rules {
                    command(f, input)
                } else {
                    run(f, input)
                }
            })?,
        )?;
    }
    api.set(
        c"airAccessAsync",
        function(f, "airAccessAsync", 1, 1, |f, a| {
            async_result(f, || {
                then(
                    invoke(
                        f.get(c"nativeStore")?,
                        c"airAccessAsync",
                        &[stringify(a[0])?],
                    )?,
                    f,
                    |_, v| parse(v),
                )
            })
        })?,
    )?;
    api.set(
        c"warmMigrationRows",
        function(f, "warmMigrationRows", 0, 0, |f, _| {
            async_result(f, || {
                warm_next(
                    fields(f, &[("owner", f), ("index", num(f, 0.)?)])?,
                    undef(f)?,
                )
            })
        })?,
    )?;
    api.set(
        c"shellContextSeed",
        function(f, "shellContextSeed", 4, 4, |f, a| {
            command(
                f,
                fields(
                    f,
                    &[
                        ("op", text(f, "shellContextSeed")?),
                        ("id", a[0]),
                        ("first", a[1]),
                        ("fallback", a[2]),
                        ("snapshotJson", stringify(a[3])?),
                    ],
                )?,
            )
        })?,
    )?;
    for (name, shape) in [("cachedList", "rows"), ("cachedEntries", "entries")] {
        api.set_key(
            text(f, name)?,
            function(f, name, 1, 1, move |f, a| {
                slice(cached(f, shape, a[0])?.get(c"rows")?, 0., None)
            })?,
        )?;
    }
    api.set(
        c"cachedById",
        function(f, "cachedById", 1, 1, |f, a| {
            let mirror = cached(f, "rows", a[0])?;
            let existing = mirror.get(c"byId")?;
            if existing.truthy()? {
                return Ok(existing);
            }
            let by_id = map(f)?;
            mirror.get(c"rows")?.for_each(|row| {
                if row.truthy()? && row.get(c"id")?.kind()? == sys::ValueType::napi_string {
                    call(by_id, c"set", &[row.get(c"id")?, row])?;
                }
                Ok(())
            })?;
            mirror.assign(c"byId", by_id)?;
            Ok(by_id)
        })?,
    )?;
    api.set(
        c"set",
        function(f, "set", 3, 3, |f, a| {
            run(
                f,
                fields(
                    f,
                    &[
                        ("op", text(f, "set")?),
                        ("kind", a[0]),
                        ("id", a[1]),
                        ("body", stringify(a[2])?),
                    ],
                )?,
            )?;
            Ok(a[2])
        })?,
    )?;
    api.set(
        c"transaction",
        function(f, "transaction", 1, 1, |f, a| {
            let frame = run(f, fields(f, &[("op", text(f, "begin")?)])?)?;
            let outcome = (|| {
                let result = a[0].call_plain(&[])?;
                if result.truthy()? && callable(result.get(c"then")?)? {
                    return Err(result.type_error("任务仓储事务回调必须同步"));
                }
                run(
                    f,
                    fields(f, &[("op", text(f, "commit")?), ("frame", frame)])?,
                )?;
                Ok(result)
            })();
            match outcome {
                Ok(v) => Ok(v),
                Err(e) => {
                    let error = error_value(f, e)?;
                    if let Err(e) = run(
                        f,
                        fields(f, &[("op", text(f, "rollback")?), ("frame", frame)])?,
                    ) {
                        error.assign(c"rollbackError", error_value(f, e)?)?;
                    }
                    call(f.get(c"mirrors")?, c"clear", &[])?;
                    Err(error.throw_error())
                }
            }
        })?,
    )?;
    api.set(
        c"close",
        function(f, "close", 0, 0, |f, _| {
            run(f, fields(f, &[("op", text(f, "close")?)])?)?;
            call(f.get(c"mirrors")?, c"clear", &[])?;
            undef(f)
        })?,
    )?;
    Ok(api)
}
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    fields(
        p,
        &[(
            "createTaskShellStore",
            function(p, "createTaskShellStore", 1, 1, |p, a| create(p, a[0]))?,
        )],
    )
}

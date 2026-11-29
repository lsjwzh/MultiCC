use super::*;

fn verify<'a>(store: L<'a>, id: L<'a>, task: L<'a>) -> Result<L<'a>> {
    call(
        store,
        c"rule",
        &[fields(
            store,
            &[
                ("action", text(store, "roleVerify")?),
                ("id", id),
                ("taskId", task),
            ],
        )?],
    )
}
fn facts<'a>(f: L<'a>, task: L<'a>, rule: L<'a>) -> Result<L<'a>> {
    let record = call(f.get(c"store")?, c"get", &[text(f, "task")?, task])?;
    let deps = f.get(c"deps")?;
    rule.assign(
        c"record",
        if record.truthy()? {
            deps.get(c"getRecord")?
                .call_plain(&[record.get(c"sessionId")?])?
        } else {
            null(f)?
        },
    )?;
    let directory = if record.truthy()? {
        let get = deps.get(c"getDirectory")?;
        if get.nullish()? {
            undef(f)?
        } else {
            get.call_plain(&[record.get(c"dirId")?])?
        }
    } else {
        null(f)?
    };
    rule.assign(c"directory", directory)?;
    call(f.get(c"store")?, c"rule", &[rule])
}
fn finish(f: L<'_>) -> Result<L<'_>> {
    let deps = f.get(c"deps")?;
    let record = f.get(c"record")?;
    let desc = f.get(c"descriptor")?;
    let opts = desc.get(c"opts")?;
    let checkpoint =
        call(deps.get(c"records")?, c"get", &[record.get(c"id")?])?.get(c"taskRoleCheckpoint")?;
    if checkpoint.truthy()?
        && (!record.get(c"cliSessionId")?.truthy()?
            || call(deps, c"getState", &[record.get(c"id")?])?
                .optional(c"chatTurnCount")?
                .is_number(0.)?)
    {
        let rendered = call(
            context(f.get(c"ports")?)?,
            c"renderSnapshots",
            &[array_of(f, &[checkpoint])?],
        )?;
        opts.assign(
            c"taskContextSeed",
            concat(
                f,
                &[or(opts.get(c"taskContextSeed")?, text(f, "")?)?, rendered],
            )?,
        )?;
    }
    opts.assign(c"taskRoleSnapshotId", f.get(c"snapshot")?.get(c"id")?)?;
    undef(f)
}
fn closed<'a>(f: L<'a>, closed: L<'a>) -> Result<L<'a>> {
    if !closed.optional(c"closed")?.is_true()? {
        return Err(failure(
            f,
            "role_native_close_unverified",
            "role_native_close_unverified",
        )?);
    }
    let deps = f.get(c"deps")?;
    let desc = f.get(c"descriptor")?;
    let record = f.get(c"record")?;
    let snapshot = f.get(c"snapshot")?;
    let store = f.get(c"store")?;
    if call(deps, c"hasBackground", &[desc.get(c"sessionId")?])?.truthy()? {
        return Err(failure(f, "role_writer_busy", "role_writer_busy")?);
    }
    let checkpoint = if deps.get(c"snapshotTaskHistory")?.truthy()? {
        call(
            deps,
            c"snapshotTaskHistory",
            &[desc.get(c"sessionId")?, f.get(c"task")?.get(c"id")?],
        )?
    } else {
        let loader = deps.get(c"loadHistory")?;
        let rows = if loader.nullish()? {
            undef(f)?
        } else {
            loader.call(deps, &[desc.get(c"sessionId")?])?
        };
        call(
            context(f.get(c"ports")?)?,
            c"snapshotHistory",
            &[f.get(c"task")?.get(c"id")?, or(rows, array(f)?)?],
        )?
    };
    let archive = hash(
        f.get(c"ports")?,
        array_of(
            f,
            &[
                desc.get(c"sessionId")?,
                or(record.get(c"taskRoleEpoch")?, null(f)?)?,
                snapshot.get(c"id")?,
            ],
        )?,
    )?;
    if !call(
        store,
        c"get",
        &[text(f, "task-role:native-archive")?, archive],
    )?
    .truthy()?
    {
        call(
            store,
            c"set",
            &[
                text(f, "task-role:native-archive")?,
                archive,
                fields(
                    f,
                    &[
                        ("sessionId", record.get(c"id")?),
                        ("fromEpoch", or(record.get(c"taskRoleEpoch")?, null(f)?)?),
                        ("toEpoch", snapshot.get(c"id")?),
                        ("cliSessionId", or(record.get(c"cliSessionId")?, null(f)?)?),
                        (
                            "streamSessionId",
                            or(record.get(c"_streamSessionId")?, null(f)?)?,
                        ),
                        ("cliStates", or(record.get(c"cliStates")?, fields(f, &[])?)?),
                        ("checkpoint", checkpoint),
                        ("createdAt", now(f)?),
                    ],
                )?,
            ],
        )?;
    }
    f.set(c"checkpoint", checkpoint)?;
    call(
        deps.get(c"persistence")?,
        c"mutate",
        &[
            text(f, "task-role.activate")?,
            function(f, "", 1, 1, |f, a| {
                let current = call(a[0], c"get", &[f.get(c"record")?.get(c"id")?])?;
                let s = f.get(c"snapshot")?;
                current.assign(c"taskRoleEpoch", s.get(c"id")?)?;
                current.assign(
                    c"rolePrompt",
                    or(
                        s.get(c"prompt")?,
                        text(f, "按当前任务目标协作。没有额外角色设定。")?,
                    )?,
                )?;
                current.assign(c"rolePresetId", null(f)?)?;
                current.assign(c"cliSessionId", null(f)?)?;
                current.delete(c"_streamSessionId")?;
                values(or(current.get(c"cliStates")?, fields(f, &[])?)?)?.for_each(|state| {
                    state.assign(c"cliSessionId", null(f)?)?;
                    state.assign(c"streamSessionId", null(f)?)
                })?;
                current.assign(c"taskRoleCheckpoint", f.get(c"checkpoint")?)?;
                undef(f)
            })?,
        ],
    )?;
    let live = call(deps, c"getState", &[record.get(c"id")?])?;
    if live.truthy()? {
        live.assign(c"chatTurnCount", num(f, 0.)?)?;
    }
    finish(f)
}
fn prepare<'a>(p: L<'a>, store: L<'a>, desc: L<'a>, deps: L<'a>) -> Result<L<'a>> {
    let receipt_id = desc.get(c"opts")?.get(c"taskShellReceiptId")?;
    let mut receipt = if receipt_id.truthy()? {
        call(store, c"get", &[text(p, "receipt")?, receipt_id])?
    } else {
        receipt_id
    };
    if !receipt.optional(c"roleSnapshotId")?.truthy()? {
        return undef(p);
    }
    let task = call(store, c"get", &[text(p, "task")?, receipt.get(c"taskId")?])?;
    let record = call(deps.get(c"records")?, c"get", &[desc.get(c"sessionId")?])?;
    let mut snapshot = verify(store, receipt.get(c"roleSnapshotId")?, null(p)?)?;
    let intent = receipt.optional(c"payload")?.optional(c"intent")?;
    if task.truthy()?
        && (is(intent, "answer")? || is(intent, "steer")? || is(intent, "cancel")?)
        && snapshot.truthy()?
        && !snapshot.get(c"taskId")?.equals(task.get(c"id")?)?
        && task
            .get(c"separatedFromTaskId")?
            .equals(snapshot.get(c"taskId")?)?
    {
        let origin_id = call(
            store,
            c"get",
            &[
                text(p, "delivery:run")?,
                receipt.get(c"payload")?.get(c"turnId")?,
            ],
        )?
        .optional(c"binding")?
        .optional(c"receiptId")?;
        let origin = if origin_id.truthy()? {
            call(store, c"get", &[text(p, "receipt")?, origin_id])?
        } else {
            origin_id
        };
        let binding = call(
            store,
            c"get",
            &[text(p, "task-role:binding")?, task.get(c"id")?],
        )?;
        if origin
            .optional(c"taskId")?
            .equals(snapshot.get(c"taskId")?)?
            && origin
                .get(c"roleSnapshotId")?
                .equals(snapshot.get(c"id")?)?
            && binding.optional(c"taskId")?.equals(task.get(c"id")?)?
        {
            let previous = receipt.get(c"roleSnapshotId")?;
            let id = call(
                store,
                c"rule",
                &[fields(
                    p,
                    &[("action", text(p, "roleMaterialize")?), ("value", binding)],
                )?],
            )?;
            receipt = spread(receipt)?;
            receipt.assign(c"roleSnapshotId", id)?;
            receipt.assign(
                c"movedRoleSnapshot",
                fields(
                    p,
                    &[
                        ("from", previous),
                        ("sourceTaskId", snapshot.get(c"taskId")?),
                        ("repairedAt", now(p)?),
                    ],
                )?,
            )?;
            call(
                store,
                c"set",
                &[text(p, "receipt")?, receipt.get(c"id")?, receipt],
            )?;
            snapshot = verify(store, id, task.get(c"id")?)?;
        }
    }
    if !task.truthy()?
        || !task.get(c"sessionId")?.equals(desc.get(c"sessionId")?)?
        || !record.truthy()?
        || !snapshot.truthy()?
        || !snapshot.get(c"taskId")?.equals(task.get(c"id")?)?
    {
        return Err(failure(
            p,
            "role_snapshot_unverified",
            "role_snapshot_unverified",
        )?);
    }
    let f = fields(
        p,
        &[
            ("ports", p),
            ("store", store),
            ("descriptor", desc),
            ("deps", deps),
            ("record", record),
            ("task", task),
            ("snapshot", snapshot),
        ],
    )?;
    if !record.get(c"taskRoleEpoch")?.equals(snapshot.get(c"id")?)? {
        if call(deps, c"hasBackground", &[desc.get(c"sessionId")?])?.truthy()? {
            return Err(failure(p, "role_writer_busy", "role_writer_busy")?);
        }
        then(
            call(deps, c"closePersistent", &[desc.get(c"sessionId")?])?,
            f,
            closed,
        )
    } else {
        finish(f)
    }
}
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    fields(
        p,
        &[
            (
                "prepareRoleContext",
                function(p, "prepareRoleContext", 3, 3, |p, a| {
                    async_result(p, || prepare(p, a[0], a[1], a[2]))
                })?,
            ),
            (
                "createRoleBindings",
                function(p, "createRoleBindings", 2, 2, |p, a| {
                    let deps = fields(
                        p,
                        &[
                            ("getRecord", a[1].get(c"getRecord")?),
                            ("getDirectory", a[1].get(c"getDirectory")?),
                            ("assertWritable", a[1].get(c"assertWritable")?),
                        ],
                    )?;
                    let f = fields(p, &[("store", a[0]), ("deps", deps)])?;
                    let api = fields(p, &[])?;
                    for (name, action) in [("current", "roleCurrent"), ("snapshot", "roleSnapshot")]
                    {
                        api.set_key(
                            text(p, name)?,
                            function(f, name, 1, 1, move |f, a| {
                                facts(
                                    f,
                                    a[0],
                                    fields(f, &[("action", text(f, action)?), ("taskId", a[0])])?,
                                )
                            })?,
                        )?;
                    }
                    api.set(
                        c"inherit",
                        function(f, "inherit", 2, 2, |f, a| {
                            facts(
                                f,
                                a[0],
                                fields(
                                    f,
                                    &[
                                        ("action", text(f, "roleInherit")?),
                                        ("sourceTaskId", a[0]),
                                        ("taskId", a[1]),
                                    ],
                                )?,
                            )
                        })?,
                    )?;
                    api.set(
                        c"isSnapshotFor",
                        function(f, "isSnapshotFor", 2, 2, |f, a| {
                            flag(f, verify(f.get(c"store")?, a[1], a[0])?.truthy()?)
                        })?,
                    )?;
                    api.set(
                        c"update",
                        function(f, "update", 1, 2, |f, a| {
                            let input = default_object(a[1])?;
                            let store = f.get(c"store")?;
                            call(
                                store,
                                c"rule",
                                &[fields(
                                    f,
                                    &[("action", text(f, "roleValidate")?), ("input", input)],
                                )?],
                            )?;
                            let frame = fields(
                                f,
                                &[
                                    ("store", store),
                                    ("deps", f.get(c"deps")?),
                                    ("taskId", a[0]),
                                    ("input", input),
                                ],
                            )?;
                            call(
                                store,
                                c"transaction",
                                &[function(frame, "", 0, 0, |f, _| {
                                    let assert = f.get(c"deps")?.get(c"assertWritable")?;
                                    if !assert.undefined()? {
                                        assert.call_plain(&[f.get(c"taskId")?])?;
                                    }
                                    facts(
                                        f,
                                        f.get(c"taskId")?,
                                        fields(
                                            f,
                                            &[
                                                ("action", text(f, "roleUpdate")?),
                                                ("taskId", f.get(c"taskId")?),
                                                ("input", f.get(c"input")?),
                                                ("now", now(f)?),
                                            ],
                                        )?,
                                    )
                                })?],
                            )
                        })?,
                    )?;
                    Ok(api)
                })?,
            ),
        ],
    )
}

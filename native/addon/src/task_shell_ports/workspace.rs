use super::*;

fn shared<'a>(p: L<'a>, records: L<'a>, id: L<'a>, dir: L<'a>) -> Result<L<'a>> {
    call(
        native(p)?,
        c"sessionSharedWorkspace",
        &[records, id, dir, p.get(c"existsSync")?],
    )
}
fn group<'a>(h: L<'a>, id: L<'a>) -> Result<L<'a>> {
    or(
        call(h.get(c"deps")?.get(c"records")?, c"get", &[id])?
            .optional(c"workspaceOwnerSessionId")?,
        id,
    )
}
fn running<'a>(h: L<'a>, id: L<'a>) -> Result<bool> {
    let deps = h.get(c"deps")?;
    let state = call(deps, c"getChatState", &[id])?;
    if call(
        native(h.get(c"ports")?)?,
        c"sessionRuntimeIsChatStateBusy",
        &[state],
    )?
    .truthy()?
    {
        return Ok(true);
    }
    let work = call(deps, c"getWorkHost", &[])?;
    if !work.nullish()? && call(work, c"isRunActive", &[id])?.truthy()? {
        return Ok(true);
    }
    optional_call(deps, c"hasBackground", &[id])?.truthy()
}
fn busy<'a>(h: L<'a>, id: L<'a>) -> Result<bool> {
    let key = group(h, id)?;
    if call(h.get(c"locks")?, c"has", &[key])?.truthy()? {
        return Ok(true);
    }
    let mut found = false;
    call(h.get(c"deps")?.get(c"records")?, c"values", &[])?.for_each_while(|r| {
        let rid = r.get(c"id")?;
        if !rid.equals(id)? && group(h, rid)?.equals(key)? {
            found = running(h, rid)?;
        }
        Ok(!found)
    })?;
    Ok(found)
}
fn record(f: L<'_>) -> Result<L<'_>> {
    f.get(c"record")
}
fn deps(f: L<'_>) -> Result<L<'_>> {
    f.get(c"host")?.get(c"deps")
}
fn actor<'a>(
    f: L<'a>,
    label: &str,
    callback: for<'b> fn(L<'b>, L<'b>) -> Result<L<'b>>,
) -> Result<L<'a>> {
    let p = f.get(c"host")?.get(c"ports")?;
    call(
        p.get(c"repoActor")?,
        c"run",
        &[
            f.get(c"dir")?.get(c"path")?,
            text(f, label)?,
            function(f, "", 1, 1, move |f, a| {
                async_result(f, || callback(f, a[0]))
            })?,
            fields(f, &[("sessionId", f.get(c"sid")?)])?,
        ],
    )
}
fn git<'a>(f: L<'a>, args: L<'a>) -> Result<L<'a>> {
    f.get(c"execGit")?
        .call_plain(&[record(f)?.get(c"worktreePath")?, args])
}
fn prepared<'a>(f: L<'a>, _: L<'a>) -> Result<L<'a>> {
    call(
        deps(f)?,
        c"persistRecords",
        &[
            text(f, "task-shell.workspace-migration")?,
            function(f, "", 1, 1, |f, a| {
                let current = call(a[0], c"get", &[record(f)?.get(c"id")?])?;
                let retired = list(or(current.get(c"retiredWorktrees")?, array(f)?)?)?;
                push(
                    retired,
                    fields(
                        f,
                        &[
                            ("worktreePath", current.get(c"worktreePath")?),
                            ("branch", current.get(c"branch")?),
                        ],
                    )?,
                )?;
                current.assign(c"retiredWorktrees", retired)?;
                f.get(c"host")?
                    .get(c"ports")?
                    .get(c"clearAllNativeCliStates")?
                    .call_plain(&[current])?;
                call(
                    f.global()?.get(c"Object")?,
                    c"assign",
                    &[
                        current,
                        f.get(c"target")?,
                        fields(
                            f,
                            &[(
                                "workspaceOwnerSessionId",
                                f.get(c"owner")?.get(c"sourceSessionId")?,
                            )],
                        )?,
                    ],
                )?;
                undef(f)
            })?,
        ],
    )?;
    optional_call(deps(f)?, c"resetChatState", &[record(f)?.get(c"id")?])?;
    undef(f)
}
fn migration_actor<'a>(f: L<'a>, port: L<'a>) -> Result<L<'a>> {
    f.set(c"execGit", port.get(c"execGit")?)?;
    then(
        git(
            f,
            strings(f, &["status", "--porcelain", "--untracked-files=all"])?,
        )?,
        f,
        |f, dirty| {
            f.set(c"dirty", dirty)?;
            let range = format!("{}..HEAD", strval(f.get(c"dir")?.get(c"baseBranch")?)?);
            then(
                git(f, strings(f, &["rev-list", "--count", &range])?)?,
                f,
                |f, ahead| {
                    if f.get(c"dirty")?.truthy()? || ahead.explicit_number()? > 0. {
                        return Err(failure(f,"legacy_workspace_has_changes","Save and merge the old task workspace before continuing in the conversation workspace")?);
                    }
                    then(
                        optional_call(deps(f)?, c"closeExecution", &[record(f)?.get(c"id")?])?,
                        f,
                        prepared,
                    )
                },
            )
        },
    )
}
fn prepare_ready(f: L<'_>) -> Result<L<'_>> {
    if running(f.get(c"host")?, record(f)?.get(c"id")?)? {
        return Err(failure(
            f,
            "legacy_workspace_busy",
            "legacy_workspace_busy",
        )?);
    }
    f.set(
        c"dir",
        call(
            deps(f)?.get(c"directories")?,
            c"get",
            &[f.get(c"task")?.get(c"dirId")?],
        )?,
    )?;
    f.set(c"sid", record(f)?.get(c"id")?)?;
    then(
        actor(f, "shell-workspace-migration", migration_actor)?,
        f,
        |f, _| undef(f),
    )
}
fn prepare<'a>(h: L<'a>, task: L<'a>, owner: L<'a>) -> Result<L<'a>> {
    if !owner.truthy()?
        || owner.get(c"standalone")?.truthy()?
        || task.get(c"taskFirst")?.truthy()?
    {
        return undef(h);
    }
    let d = h.get(c"deps")?;
    let record = call(d.get(c"records")?, c"get", &[task.get(c"sessionId")?])?;
    if !record.truthy()? || record.get(c"id")?.equals(owner.get(c"sourceSessionId")?)? {
        return undef(h);
    }
    let target = shared(
        h.get(c"ports")?,
        d.get(c"records")?,
        owner.get(c"sourceSessionId")?,
        task.get(c"dirId")?,
    )?;
    if record
        .get(c"worktreePath")?
        .equals(target.get(c"worktreePath")?)?
        && record
            .get(c"workspaceOwnerSessionId")?
            .equals(owner.get(c"sourceSessionId")?)?
    {
        return undef(h);
    }
    let f = fields(
        h,
        &[
            ("host", h),
            ("task", task),
            ("owner", owner),
            ("record", record),
            ("target", target),
        ],
    )?;
    if record.get(c"workspaceState")?.truthy()? && !is(record.get(c"workspaceState")?, "awake")? {
        then(
            optional_call(d, c"ensureWorkspaceAwake", &[record.get(c"id")?])?,
            f,
            |f, result| {
                if !result.optional(c"ok")?.truthy()? {
                    let code = strval(or(
                        result.optional(c"code")?,
                        text(f, "legacy_workspace_unavailable")?,
                    )?)?;
                    return Err(failure(f, &code, &code)?);
                }
                f.set(
                    c"record",
                    call(
                        deps(f)?.get(c"records")?,
                        c"get",
                        &[f.get(c"task")?.get(c"sessionId")?],
                    )?,
                )?;
                prepare_ready(f)
            },
        )
    } else {
        prepare_ready(f)
    }
}
fn fork_ready(f: L<'_>) -> Result<L<'_>> {
    if !record(f)?.optional(c"worktreePath")?.truthy()? {
        return Err(failure(
            f,
            "source_workspace_missing",
            "source_workspace_missing",
        )?);
    }
    let git = f.get(c"host")?.get(c"ports")?.get(c"git")?;
    then(
        call(
            git,
            c"gitWorktreeSnapshot",
            &[record(f)?.get(c"worktreePath")?, record(f)?.get(c"branch")?],
        )?,
        f,
        |f, snapshot| {
            if snapshot.get(c"changes")?.get(c"length")?.truthy()? {
                return Err(failure(
                    f,
                    "fork_source_dirty",
                    "Commit the source changes before forking; uncommitted files are not copied",
                )?);
            }
            let result = fields(
                f,
                &[
                    ("commit", snapshot.get(c"head")?),
                    ("branch", snapshot.get(c"branch")?),
                    ("sourceSessionId", f.get(c"sid")?),
                    ("sourceWorkspace", record(f)?.get(c"worktreePath")?),
                ],
            )?;
            if !f.get(c"captureHistory")?.truthy()? {
                return Ok(result);
            }
            f.set(c"result", result)?;
            then(
                f.get(c"captureHistory")?.call_plain(&[])?,
                f,
                |f, history| {
                    let result = f.get(c"result")?;
                    result.assign(c"history", history)?;
                    Ok(result)
                },
            )
        },
    )
}
fn fork_start(f: L<'_>) -> Result<L<'_>> {
    let sid = f.get(c"sid")?;
    if running(f.get(c"host")?, sid)? {
        return Err(failure(f, "fork_source_busy", "fork_source_busy")?);
    }
    let record = call(deps(f)?.get(c"records")?, c"get", &[sid])?;
    f.set(c"record", record)?;
    if record.optional(c"workspaceState")?.truthy()?
        && !is(record.get(c"workspaceState")?, "awake")?
    {
        then(
            optional_call(deps(f)?, c"ensureWorkspaceAwake", &[sid])?,
            f,
            |f, result| {
                if !result.optional(c"ok")?.truthy()? {
                    let code = strval(or(
                        result.optional(c"code")?,
                        text(f, "source_workspace_missing")?,
                    )?)?;
                    return Err(failure(f, &code, &code)?);
                }
                f.set(
                    c"record",
                    call(deps(f)?.get(c"records")?, c"get", &[f.get(c"sid")?])?,
                )?;
                fork_ready(f)
            },
        )
    } else {
        fork_ready(f)
    }
}
fn fork<'a>(h: L<'a>, task: L<'a>, owner: L<'a>, history: L<'a>) -> Result<L<'a>> {
    let mut sid = undef(h)?;
    for candidate in [
        task.get(c"sessionId")?,
        task.get(c"chatSessionId")?,
        owner.get(c"sourceSessionId")?,
    ] {
        if call(h.get(c"deps")?.get(c"records")?, c"has", &[candidate])?.truthy()? {
            sid = candidate;
            break;
        }
    }
    let key = group(h, sid)?;
    let locks = h.get(c"locks")?;
    if busy(h, sid)? || call(locks, c"has", &[key])?.truthy()? {
        return Err(failure(h, "fork_source_busy", "fork_source_busy")?);
    }
    call(locks, c"add", &[key])?;
    let f = fields(
        h,
        &[
            ("host", h),
            ("sid", sid),
            ("key", key),
            ("captureHistory", history),
        ],
    )?;
    finally(async_result(f, || fork_start(f))?, f, |f| {
        call(f.get(c"host")?.get(c"locks")?, c"delete", &[f.get(c"key")?])?;
        undef(f)
    })
}
fn independent_actor<'a>(f: L<'a>, port: L<'a>) -> Result<L<'a>> {
    f.set(c"execGit", port.get(c"execGit")?)?;
    then(
        git(
            f,
            strings(f, &["status", "--porcelain", "--untracked-files=all"])?,
        )?,
        f,
        |f, dirty| {
            f.set(c"dirty", or(dirty, text(f, "")?)?)?;
            let range = format!("{}..HEAD", strval(f.get(c"dir")?.get(c"baseBranch")?)?);
            then(
                git(f, strings(f, &["rev-list", "--count", &range])?)?,
                f,
                |f, ahead| {
                    f.set(c"ahead", num(f, zero(ahead)?)?)?;
                    then(
                        git(f, strings(f, &["rev-parse", "HEAD"])?)?,
                        f,
                        |f, head| {
                            fields(
                                f,
                                &[
                                    ("ok", flag(f, true)?),
                                    ("commit", call(head, c"trim", &[])?),
                                    ("branch", record(f)?.get(c"branch")?),
                                    ("dirty", flag(f, f.get(c"dirty")?.truthy()?)?),
                                    ("ahead", f.get(c"ahead")?),
                                    ("sourceSessionId", f.get(c"sid")?),
                                    ("sourceWorkspace", record(f)?.get(c"worktreePath")?),
                                    ("baseBranch", f.get(c"dir")?.get(c"baseBranch")?),
                                ],
                            )
                        },
                    )
                },
            )
        },
    )
}
fn independent<'a>(h: L<'a>, task: L<'a>) -> Result<L<'a>> {
    let deps = h.get(c"deps")?;
    let mut sid = undef(h)?;
    for candidate in [task.get(c"sessionId")?, task.get(c"chatSessionId")?] {
        if call(deps.get(c"records")?, c"has", &[candidate])?.truthy()? {
            sid = candidate;
            break;
        }
    }
    let record = if sid.truthy()? {
        call(deps.get(c"records")?, c"get", &[sid])?
    } else {
        sid
    };
    if !record.optional(c"worktreePath")?.truthy()? || !record.get(c"branch")?.truthy()? {
        return fields(
            h,
            &[
                ("ok", flag(h, false)?),
                ("reason", text(h, "workspace_missing")?),
            ],
        );
    }
    let dir = call(deps.get(c"directories")?, c"get", &[task.get(c"dirId")?])?;
    if !dir.truthy()? {
        return fields(
            h,
            &[
                ("ok", flag(h, false)?),
                ("reason", text(h, "directory_missing")?),
            ],
        );
    }
    let f = fields(
        h,
        &[("host", h), ("sid", sid), ("record", record), ("dir", dir)],
    )?;
    caught(
        async_result(f, || {
            actor(f, "task-independent-baseline", independent_actor)
        })?,
        f,
        |f, _| {
            fields(
                f,
                &[
                    ("ok", flag(f, false)?),
                    ("reason", text(f, "workspace_unreadable")?),
                ],
            )
        },
    )
}
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    fields(
        p,
        &[
            (
                "sharedWorkspace",
                function(p, "sharedWorkspace", 3, 3, |p, a| {
                    shared(p, a[0], a[1], a[2])
                })?,
            ),
            (
                "createShellWorkspaceHost",
                function(p, "createShellWorkspaceHost", 1, 1, |p, a| {
                    let h = fields(p, &[("ports", p), ("deps", a[0]), ("locks", set(p)?)])?;
                    fields(
                        p,
                        &[
                            ("group", function(h, "group", 1, 1, |h, a| group(h, a[0]))?),
                            (
                                "busy",
                                function(h, "busy", 1, 1, |h, a| flag(h, busy(h, a[0])?))?,
                            ),
                            (
                                "prepareExecution",
                                function(h, "prepareExecution", 2, 2, |h, a| {
                                    async_result(h, || prepare(h, a[0], a[1]))
                                })?,
                            ),
                            (
                                "captureForkBaseline",
                                function(h, "captureForkBaseline", 3, 3, |h, a| {
                                    async_result(h, || fork(h, a[0], a[1], a[2]))
                                })?,
                            ),
                            (
                                "captureIndependentBaseline",
                                function(h, "captureIndependentBaseline", 1, 1, |h, a| {
                                    async_result(h, || independent(h, a[0]))
                                })?,
                            ),
                        ],
                    )
                })?,
            ),
        ],
    )
}

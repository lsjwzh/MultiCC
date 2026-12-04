use super::*;
fn ctx<'a>(host: L<'a>, body: L<'a>, identity: L<'a>, dir: L<'a>) -> Result<L<'a>> {
    fields(
        host,
        &[
            ("host", host),
            ("body", body),
            ("identity", identity),
            ("dir", dir),
        ],
    )
}
fn output<'a>(p: L<'a>, result: L<'a>) -> Result<L<'a>> {
    fields(p, &[("result", result)])
}
fn caught<'a>(p: L<'a>, error: L<'a>) -> Result<L<'a>> {
    fields(p, &[("error", error_facts(error)?)])
}
fn d(p: L<'_>) -> Result<L<'_>> {
    deps(p.get(c"host")?)
}
fn emit<'a>(p: L<'a>, kind: &str, message: L<'a>) -> Result<L<'a>> {
    call(
        d(p)?,
        c"appendEvent",
        &[
            p.get(c"dir")?.get(c"id")?,
            text(p, kind)?,
            message,
            p.get(c"identity")?.get(c"id")?,
        ],
    )
}
fn broadcast(p: L<'_>, task: bool) -> Result<L<'_>> {
    let deps = d(p)?;
    let dir = p.get(c"dir")?;
    let identity = p.get(c"identity")?;
    let function = deps.get(c"workspaceBroadcast")?;
    let id = dir.get(c"id")?;
    let message = fields(
        p,
        &[
            ("type", text(p, "merge_status")?),
            ("sessionId", identity.get(c"id")?),
        ],
    )?;
    if task {
        message.set(c"taskId", p.get(c"body")?.get(c"taskId")?)?;
    }
    let capture = fields(
        p,
        &[
            ("deps", deps),
            ("broadcast", function),
            ("id", id),
            ("message", message),
        ],
    )?;
    then(
        call(deps, c"mergeStateFresh", &[dir, identity])?,
        capture,
        |capture, a| {
            let message = capture.get(c"message")?;
            message.set(c"mergeState", a[0])?;
            capture
                .get(c"broadcast")?
                .call(capture.get(c"deps")?, &[capture.get(c"id")?, message])?;
            undef(capture)
        },
    )
}
fn active_check(p: L<'_>, force: bool) -> Result<L<'_>> {
    if force {
        null(p)
    } else {
        function(p, "activeCheck", 0, 0, |p, _| {
            call(
                d(p)?,
                c"isWorktreeActive",
                &[p.get(c"identity")?.get(c"id")?],
            )
        })
    }
}
pub(super) fn session_merge<'a>(host: L<'a>, body: L<'a>) -> Result<L<'a>> {
    let (session, dir) = pair(host, body)?;
    if !session.truthy()? || !dir.truthy()? {
        return missing(host);
    }
    let work = async_result(host, || {
        call(deps(host)?, c"executeMergeBack", &[dir, session])
    })?;
    call(
        resolved(work)?,
        c"then",
        &[
            function(host, "", 1, 1, |p, a| output(p, a[0]))?,
            function(host, "", 1, 1, |p, a| caught(p, a[0]))?,
        ],
    )
}
pub(super) fn session_sync<'a>(host: L<'a>, body: L<'a>) -> Result<L<'a>> {
    let (session, dir) = pair(host, body)?;
    if !session.truthy()? || !dir.truthy()? {
        return missing(host);
    }
    let p = ctx(host, body, session, dir)?;
    let force = truth(body.get(c"force")?)?;
    let job = async_result(p, || {
        call(
            d(p)?,
            c"gitSyncFromBase",
            &[
                dir,
                session,
                fields(
                    p,
                    &[
                        ("force", flag(p, force)?),
                        ("activeCheck", active_check(p, force)?),
                    ],
                )?,
            ],
        )
    })?;
    call(
        resolved(job)?,
        c"then",
        &[
            function(p, "", 1, 1, |p, a| {
                let result = a[0];
                p.set(c"result", result)?;
                if !result.get(c"ok")?.truthy()? {
                    let conflicts = result.get(c"conflicts")?;
                    if conflicts.truthy()? && conflicts.get(c"length")?.truthy()? {
                        emit(
                            p,
                            "sync_conflict",
                            cat(
                                p,
                                &[
                                    text(p, "同步 rebase 冲突，需手动解决：")?,
                                    join(slice(result.get(c"conflicts")?, 0., Some(5.))?, ", ")?,
                                ],
                            )?,
                        )?;
                        return then(broadcast(p, false)?, p, |p, _| output(p, p.get(c"result")?));
                    }
                    return output(p, result);
                }
                let dir = p.get(c"dir")?;
                let session = p.get(c"identity")?;
                let suffix = if result.get(c"merged")?.truthy()? {
                    cat(p, &[result.get(c"commits")?, text(p, " commit(s)")?])?
                } else {
                    text(p, "already up to date")?
                };
                call(
                    p.get(c"host")?.get(c"log")?,
                    c"log",
                    &[cat(
                        p,
                        &[
                            text(p, "[multicc] sync ")?,
                            dir.get(c"baseBranch")?,
                            text(p, " → ")?,
                            session.get(c"branch")?,
                            text(p, ": ")?,
                            suffix,
                        ],
                    )?],
                )?;
                let note = if result.get(c"merged")?.truthy()? {
                    cat(
                        p,
                        &[
                            text(p, "从 ")?,
                            result.get(c"baseBranch")?,
                            text(p, " 同步 ")?,
                            result.get(c"commits")?,
                            text(p, " 个提交")?,
                        ],
                    )?
                } else {
                    text(p, "已是最新")?
                };
                emit(p, "synced", note)?;
                then(broadcast(p, false)?, p, |p, _| output(p, p.get(c"result")?))
            })?,
            function(p, "", 1, 1, |p, a| caught(p, a[0]))?,
        ],
    )
}
pub(super) fn session_rebase<'a>(host: L<'a>, body: L<'a>) -> Result<L<'a>> {
    let (session, dir) = pair(host, body)?;
    if !session.truthy()? || !dir.truthy()? {
        return missing(host);
    }
    let p = ctx(host, body, session, dir)?;
    let force = truth(body.get(c"force")?)?;
    let job = async_result(p, || {
        call(
            d(p)?,
            c"gitRebaseResolve",
            &[
                dir,
                session,
                text(
                    p,
                    if eq(body.get(c"action")?, "abort")? {
                        "abort"
                    } else {
                        "continue"
                    },
                )?,
                fields(p, &[("activeCheck", active_check(p, force)?)])?,
            ],
        )
    })?;
    call(
        resolved(job)?,
        c"then",
        &[
            function(p, "", 1, 1, |p, a| {
                p.set(c"result", a[0])?;
                then(broadcast(p, false)?, p, |p, _| {
                    let result = p.get(c"result")?;
                    if !result.get(c"ok")?.truthy()? {
                        return output(p, result);
                    }
                    let note = if result.get(c"aborted")?.truthy()? {
                        "rebase 已放弃，worktree 回到同步前状态"
                    } else if result.get(c"done")?.truthy()? {
                        "rebase 冲突已解决并完成同步"
                    } else {
                        "rebase 已继续"
                    };
                    emit(p, "synced", text(p, note)?)?;
                    output(p, result)
                })
            })?,
            function(p, "", 1, 1, |p, a| {
                p.set(c"error", a[0])?;
                then(broadcast(p, false)?, p, |p, _| caught(p, p.get(c"error")?))
            })?,
        ],
    )
}
pub(super) fn task_merge<'a>(host: L<'a>, body: L<'a>) -> Result<L<'a>> {
    let deps = deps(host)?;
    let info = call(deps, c"resolveTaskWorktree", &[body.get(c"taskId")?])?;
    if !valid_task(info)? {
        return fields(host, &[("missing", flag(host, true)?)]);
    }
    let identity = task_identity(info)?;
    let p = ctx(host, body, identity, info.get(c"dir")?)?;
    p.set(c"info", info)?;
    let job = async_result(p, || {
        call(d(p)?, c"gitMergeBack", &[info.get(c"dir")?, identity])
    })?;
    call(
        resolved(job)?,
        c"then",
        &[
            function(p, "", 1, 1, |p, a| {
                let result = a[0];
                if !result.get(c"ok")?.truthy()? {
                    return output(p, result);
                }
                p.set(c"result", result)?;
                let identity = p.get(c"identity")?;
                let info = p.get(c"info")?;
                let suffix = if result.get(c"merged")?.truthy()? {
                    cat(p, &[result.get(c"commits")?, text(p, " commit(s)")?])?
                } else {
                    text(p, "nothing to merge")?
                };
                call(
                    p.get(c"host")?.get(c"log")?,
                    c"log",
                    &[cat(
                        p,
                        &[
                            text(p, "[multicc] task merge ")?,
                            identity.get(c"branch")?,
                            text(p, " → ")?,
                            info.get(c"dir")?.get(c"baseBranch")?,
                            text(p, ": ")?,
                            suffix,
                        ],
                    )?],
                )?;
                let note = if result.get(c"merged")?.truthy()? {
                    cat(
                        p,
                        &[
                            text(p, "任务提交 ")?,
                            result.get(c"commits")?,
                            text(p, " 个 → ")?,
                            info.get(c"dir")?.get(c"baseBranch")?,
                        ],
                    )?
                } else {
                    text(p, "任务无新提交")?
                };
                emit(p, "merged", note)?;
                then(broadcast(p, true)?, p, |p, _| {
                    let result = p.get(c"result")?;
                    if result.get(c"merged")?.truthy()? {
                        let sync = async_result(p, || {
                            call(
                                d(p)?,
                                c"autoSyncSiblingWorktrees",
                                &[
                                    p.get(c"info")?.get(c"dir")?,
                                    p.get(c"identity")?.get(c"id")?,
                                ],
                            )
                        })?;
                        let _ = call(
                            resolved(sync)?,
                            c"catch",
                            &[function(p, "", 1, 1, |p, a| {
                                let host = p.get(c"host")?;
                                let message = cat(
                                    p,
                                    &[
                                        text(p, "[multicc] auto-sync sibling worktrees failed: ")?,
                                        host.get(c"errorText")?.call_plain(&[a[0]])?,
                                    ],
                                )?;
                                call(host.get(c"log")?, c"warn", &[message])?;
                                undef(p)
                            })?],
                        )?;
                    }
                    output(p, result)
                })
            })?,
            function(p, "", 1, 1, |p, a| {
                let host = p.get(c"host")?;
                let message = cat(
                    p,
                    &[
                        text(p, "[multicc] task merge ")?,
                        p.get(c"identity")?.get(c"id")?,
                        text(p, " failed: ")?,
                        host.get(c"errorText")?.call_plain(&[a[0]])?,
                    ],
                )?;
                call(host.get(c"log")?, c"warn", &[message])?;
                caught(p, a[0])
            })?,
        ],
    )
}
pub(super) fn task_cleanup<'a>(host: L<'a>, body: L<'a>) -> Result<L<'a>> {
    let deps = deps(host)?;
    let info = call(deps, c"resolveTaskWorktree", &[body.get(c"taskId")?])?;
    if !valid_task(info)? {
        return fields(host, &[("missing", flag(host, true)?)]);
    }
    let options = obj(host)?;
    if truth(body.get(c"force")?)? {
        options.set(c"force", flag(host, true)?)?;
    }
    let p = ctx(host, body, undef(host)?, info.get(c"dir")?)?;
    p.set(c"info", info)?;
    then(
        call(
            deps,
            c"cleanupTaskWorktree",
            &[body.get(c"taskId")?, options],
        )?,
        p,
        |p, a| {
            let result = a[0];
            if result.truthy()? && !result.get(c"ok")?.equals(flag(p, false)?)? {
                let info = p.get(c"info")?;
                let body = p.get(c"body")?;
                call(
                    p.get(c"host")?.get(c"log")?,
                    c"log",
                    &[cat(
                        p,
                        &[
                            text(p, "[multicc] task worktree cleanup ")?,
                            body.get(c"taskId")?,
                            text(p, ": ")?,
                            info.get(c"branch")?,
                            text(p, " removed")?,
                        ],
                    )?],
                )?;
                call(
                    d(p)?,
                    c"appendEvent",
                    &[
                        info.get(c"dir")?.get(c"id")?,
                        text(p, "worktree_cleanup")?,
                        text(p, "任务 worktree 已合并并清理")?,
                        task_identity(info)?.get(c"id")?,
                    ],
                )?;
                call(
                    d(p)?,
                    c"workspaceBroadcast",
                    &[
                        null(p)?,
                        fields(
                            p,
                            &[
                                ("type", text(p, "task_board_update")?),
                                ("taskIds", array_of(p, &[body.get(c"taskId")?])?),
                            ],
                        )?,
                    ],
                )?;
            }
            output(p, coalesce(result, null(p)?)?)
        },
    )
}

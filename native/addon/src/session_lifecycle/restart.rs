use super::*;
fn logger<'a>(p: L<'a>, method: &CStr, args: &[L<'a>]) -> Result<()> {
    call(p.get(c"ports")?.get(c"console")?, method, args)?;
    Ok(())
}
pub(super) fn terminal(p: L<'_>) -> Result<L<'_>> {
    let old = lookup(p, c"sessions")?;
    let rec = lookup(p, c"persistedSessions")?;
    if !old.truthy()? && !rec.truthy()? {
        return bad(p, 404, "Session not found");
    }
    if rec.truthy()? && rec.get(c"kind")?.truthy()? && !rec.get(c"kind")?.is_string("terminal")? {
        return bad(p, 400, "restart only applies to terminal sessions");
    }
    let cwd = dep(p, c"cwdForSession", &[rec])?;
    let clients = if old.truthy()? {
        list(old.get(c"clients")?)?
    } else {
        array(p)?
    };
    let p = copy(
        p,
        &[
            ("record", rec),
            ("session", old),
            ("cwd", cwd),
            ("clients", clients),
        ],
    )?;
    forget(p, c"sessions")?;
    if old.truthy()? {
        then(dep(p, c"stopOutputCapture", &[old])?, p, |p, _| {
            let old = p.get(c"session")?;
            for key in [c"exitCheckTimer", c"captureTimer"] {
                let timer = old.get(key)?;
                if timer.truthy()? {
                    p.get(c"ports")?
                        .get(c"clearInterval")?
                        .call_plain(&[timer])?;
                }
            }
            dep(p, c"cleanupPushMonitor", &[p.get(c"id")?])?;
            clear(old.get(c"clients")?)?;
            kill_terminal(p)
        })
    } else {
        kill_terminal(p)
    }
}
fn kill_terminal(p: L<'_>) -> Result<L<'_>> {
    then(dep(p, c"tmuxKillSession", &[p.get(c"id")?])?, p, |p, _| {
        let rec = record(p)?;
        if !rec.truthy()? {
            return respawn(p);
        }
        let p = copy(
            p,
            &[
                ("nextWorktreePath", rec.get(c"worktreePath")?),
                ("nextBranch", rec.get(c"branch")?),
            ],
        )?;
        let dir = get(deps(p)?.get(c"directories")?, rec.get(c"dirId")?)?;
        if dir.truthy()?
            && (!rec.get(c"worktreePath")?.truthy()?
                || !call(
                    deps(p)?.get(c"fs")?,
                    c"existsSync",
                    &[rec.get(c"worktreePath")?],
                )?
                .truthy()?)
        {
            let p = copy(p, &[("dir", dir)])?;
            return then(dep(p, c"ensureDirGitReady", &[dir])?, p, |p, a| {
                if !a[0].get(c"ok")?.truthy()? {
                    return persist_terminal(p);
                }
                let job = async_result(p, || {
                    let dir = p.get(c"dir")?;
                    then(
                        dep(
                            p,
                            c"gitWorktreeAdd",
                            &[dir.get(c"path")?, p.get(c"id")?, dir.get(c"baseBranch")?],
                        )?,
                        p,
                        |p, a| {
                            let worktree_path = a[0].get(c"worktreePath")?;
                            let branch = a[0].get(c"branch")?;
                            p.set(c"nextWorktreePath", worktree_path)?;
                            p.set(c"nextBranch", branch)?;
                            undef(p)
                        },
                    )
                })?;
                let job = recover(job, p, |p, a| {
                    logger(
                        p,
                        c"warn",
                        &[text(
                            p,
                            &format!(
                                "[multicc] restart: worktree recreate failed for {}: {}",
                                s(p.get(c"id")?)?,
                                s(a[0].get(c"message")?)?
                            ),
                        )?],
                    )?;
                    undef(p)
                })?;
                then(job, p, |p, _| persist_terminal(p))
            });
        }
        persist_terminal(p)
    })
}
fn persist_terminal(p: L<'_>) -> Result<L<'_>> {
    mutate(p, "http.restart-session", |p, _| {
        let rec = record(p)?;
        rec.assign(c"cliSessionId", null(p)?)?;
        rec.assign(c"worktreePath", p.get(c"nextWorktreePath")?)?;
        rec.assign(c"branch", p.get(c"nextBranch")?)?;
        undef(p)
    })?;
    respawn(p)
}
fn respawn(p: L<'_>) -> Result<L<'_>> {
    let job = async_result(p, || {
        then(dep(p, c"createSession", &[p.get(c"id")?])?, p, |p, _| {
            logger(
                p,
                c"log",
                &[text(
                    p,
                    &format!(
                        "[multicc] Session {} restarted in {}",
                        s(p.get(c"id")?)?,
                        s(p.get(c"cwd")?)?
                    ),
                )?],
            )?;
            dep(
                p,
                c"broadcastTo",
                &[
                    p.get(c"clients")?,
                    fields(p, &[("type", text(p, "restart")?)])?,
                ],
            )?;
            reply(
                p,
                200,
                fields(p, &[("ok", flag(p, true)?), ("cwd", p.get(c"cwd")?)])?,
            )?;
            undef(p)
        })
    })?;
    recover(job, p, |p, a| {
        logger(p, c"error", &[text(p, "[multicc] Restart failed:")?, a[0]])?;
        reply(p, 500, fields(p, &[("error", a[0].get(c"message")?)])?)?;
        undef(p)
    })
}
pub(super) fn spawn(p: L<'_>) -> Result<L<'_>> {
    let rec = lookup(p, c"persistedSessions")?;
    let cs = lookup(p, c"chatSessions")?;
    if !rec.truthy()? && !cs.truthy()? {
        return bad(p, 404, "Session not found");
    }
    if rec.truthy()? && rec.get(c"kind")?.truthy()? && !rec.get(c"kind")?.is_string("chat")? {
        return bad(
            p,
            400,
            "restart-spawn only applies to chat sessions; terminal sessions use /restart",
        );
    }
    let stream = p
        .catch(|| call(dep(p, c"getChatStream", &[])?, c"status", &[p.get(c"id")?]))?
        .unwrap_or(null(p)?);
    let before = fields(
        p,
        &[
            ("alive", flag(p, stream.optional(c"alive")?.truthy()?)?),
            ("busy", flag(p, stream.optional(c"busy")?.truthy()?)?),
            ("queued", or(stream.optional(c"queued")?, num(p, 0.)?)?),
            ("pid", or(stream.optional(c"pid")?, null(p)?)?),
            (
                "isStreaming",
                flag(p, cs.optional(c"isStreaming")?.truthy()?)?,
            ),
        ],
    )?;
    let p = copy(
        p,
        &[
            ("record", rec),
            ("chat", cs),
            ("before", before),
            ("cancelled", null(p)?),
        ],
    )?;
    let host = if callable(deps(p)?.get(c"getSessionWorkHost")?)? {
        dep(p, c"getSessionWorkHost", &[])?
    } else {
        null(p)?
    };
    if host.truthy()? && callable(host.get(c"cancelActiveTurn")?)? {
        let job = async_result(p, || {
            call(
                host,
                c"cancelActiveTurn",
                &[
                    p.get(c"id")?,
                    fields(
                        p,
                        &[
                            ("reason", text(p, "restart_spawn")?),
                            ("killReason", text(p, "restart_spawn")?),
                            ("source", text(p, "restart_spawn")?),
                        ],
                    )?,
                ],
            )
        })?;
        let job = recover(job, p, |p, a| {
            fields(
                p,
                &[
                    ("ok", flag(p, false)?),
                    ("code", text(p, "cancel_failed")?),
                    ("error", a[0].get(c"message")?),
                ],
            )
        })?;
        return then(job, p, |p, a| {
            p.set(c"cancelled", a[0])?;
            cancelled(p)
        });
    }
    cancelled(p)
}
fn cancelled(p: L<'_>) -> Result<L<'_>> {
    let cancelled = p.get(c"cancelled")?;
    let cs = p.get(c"chat")?;
    if !cancelled.truthy()? || !cancelled.get(c"ok")?.is_true()? {
        finish(p, cs, "restart_spawn")?;
    }
    reap(p, "restart_spawn")?;
    if let Err(error) = close(p) {
        let e = caught_value(p, error)?;
        logger(
            p,
            c"warn",
            &[text(
                p,
                &format!(
                    "[multicc] restart-spawn: stream close failed for {}: {}",
                    s(p.get(c"id")?)?,
                    s(e.get(c"message")?)?
                ),
            )?],
        )?;
    }
    if cs.truthy()? {
        kill(cs)?;
        cs.assign(c"claudeProc", null(p)?)?;
        cs.assign(c"isStreaming", flag(p, false)?)?;
        replay(p, c"clear")?;
        cs.assign(c"lineBuf", text(p, "")?)?;
        cs.assign(c"currentAssistantText", text(p, "")?)?;
        cs.assign(c"currentToolCalls", array(p)?)?;
        cs.assign(c"_activeTurn", null(p)?)?;
        cs.assign(c"_activeRunner", null(p)?)?;
    }
    let rec = record(p)?;
    let mut archived = null(p)?;
    if rec.truthy()? {
        let result = call(
            p.get(c"guard")?,
            c"enforce",
            &[rec, fields(p, &[("force", flag(p, true)?)])?],
        )?;
        if result.get(c"action")?.is_string("archived")? {
            rec.assign(c"cliSessionId", null(p)?)?;
            mutate(p, "http.restart-spawn-rollout-archive", |p, a| {
                let rec = get(a[0], p.get(c"id")?)?;
                if rec.truthy()? {
                    rec.assign(c"cliSessionId", null(p)?)?;
                }
                undef(p)
            })?;
            archived = call(
                result.get(c"archived")?,
                c"map",
                &[function(p, "archivedInfo", 1, 1, |_, a| {
                    pick(a[0], &[c"file", c"sizeBytes", c"archivedTo"])
                })?],
            )?;
            logger(
                p,
                c"log",
                &[text(
                    p,
                    &format!(
                        "[multicc] restart-spawn {}: codex rollout archived: {}",
                        s(p.get(c"id")?)?,
                        s(stringify(archived)?)?
                    ),
                )?],
            )?;
        }
    }
    if rec.truthy()? {
        event(p, "session_spawn_restarted", p.get(c"id")?)?;
    }
    logger(
        p,
        c"log",
        &[text(
            p,
            &format!(
                "[multicc] restart-spawn {}: {}",
                s(p.get(c"id")?)?,
                s(stringify(p.get(c"before")?)?)?
            ),
        )?],
    )?;
    reply(
        p,
        200,
        fields(
            p,
            &[
                ("ok", flag(p, true)?),
                ("before", p.get(c"before")?),
                ("cancelled", cancelled),
                ("rolloutArchived", archived),
                (
                    "cli",
                    or(rec.optional(c"cli")?, or(cs.optional(c"cli")?, null(p)?)?)?,
                ),
            ],
        )?,
    )?;
    undef(p)
}

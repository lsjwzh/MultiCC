use super::*;
fn failure<'a>(p: L<'a>, status: u16, body: L<'a>) -> Result<L<'a>> {
    fields(
        p,
        &[
            ("ok", flag(p, false)?),
            ("status", num(p, status as f64)?),
            ("body", body),
        ],
    )
}
fn invalid<'a>(p: L<'a>, status: u16, message: &str) -> Result<L<'a>> {
    failure(p, status, fields(p, &[("error", text(p, message)?)])?)
}
pub(super) fn public<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(p, || {
        run(copy(
            p,
            &[
                ("id", a[0]),
                ("targetId", a[1]),
                ("opts", with_default(a[2], obj(p)?)?),
            ],
        )?)
    })
}
pub(super) fn route(p: L<'_>) -> Result<L<'_>> {
    let req = p.get(c"req")?;
    let target = call(
        or(req.get(c"body")?.get(c"dirId")?, text(p, "")?)?,
        c"trim",
        &[],
    )?;
    if !target.truthy()? {
        return bad(p, 400, "dirId required (cwd is now owned by the directory)");
    }
    let opts = fields(
        p,
        &[
            ("force", flag(p, force(req)?)?),
            (
                "carry",
                flag(p, req.get(c"body")?.optional(c"carry")?.is_true()?)?,
            ),
        ],
    )?;
    then(
        run(copy(p, &[("targetId", target), ("opts", opts)])?)?,
        p,
        |p, a| {
            if !a[0].get(c"ok")?.truthy()? && a[0].get(c"status")?.truthy()? {
                reply(p, a[0].get(c"status")?.number()? as u16, a[0].get(c"body")?)
            } else {
                reply(p, 200, a[0])?;
                undef(p)
            }
        },
    )
}
fn run(p: L<'_>) -> Result<L<'_>> {
    let target = get(deps(p)?.get(c"directories")?, p.get(c"targetId")?)?;
    if !target.truthy()? {
        return invalid(p, 404, "target directory not found");
    }
    let rec = lookup(p, c"persistedSessions")?;
    if !rec.truthy()? {
        return invalid(p, 404, "session not found");
    }
    if rec.get(c"dirId")?.equals(p.get(c"targetId")?)? {
        return fields(
            p,
            &[
                ("ok", flag(p, true)?),
                ("unchanged", flag(p, true)?),
                ("cwd", target.get(c"path")?),
            ],
        );
    }
    if !call(deps(p)?.get(c"fs")?, c"existsSync", &[target.get(c"path")?])?.truthy()? {
        return invalid(
            p,
            400,
            &format!(
                "directory path missing on disk: {}",
                s(target.get(c"path")?)?
            ),
        );
    }
    let forced = p.get(c"opts")?.get(c"force")?.is_true()?;
    let terminal = lookup(p, c"sessions")?;
    let chat = lookup(p, c"chatSessions")?;
    let background = match p.catch(|| dep(p, c"hasLiveBackgroundTasks", &[p.get(c"id")?]))? {
        Some(v) => v.is_true()?,
        None => true,
    };
    let active = background
        || terminal.truthy()?
        || call(
            p.get(c"ports")?.get(c"addon")?,
            c"sessionRuntimeIsChatStateBusy",
            &[chat],
        )?
        .truthy()?
        || or(chat.optional(c"clients")?.optional(c"size")?, num(p, 0.)?)?.number()? > 0.;
    if active && !forced {
        return failure(
            p,
            409,
            fields(
                p,
                &[
                    ("ok", flag(p, false)?),
                    ("blocked", flag(p, true)?),
                    ("reasons", strings(p, &["active"])?),
                    ("error", text(p, "active session cannot be relocated")?),
                ],
            )?,
        );
    }
    let p = copy(
        p,
        &[
            ("target", target),
            ("record", rec),
            (
                "oldDir",
                get(deps(p)?.get(c"directories")?, rec.get(c"dirId")?)?,
            ),
            ("chat", chat),
            ("force", flag(p, forced)?),
            ("active", flag(p, active)?),
        ],
    )?;
    then(dep(p, c"ensureDirGitReady", &[target])?, p, ready)
}
fn ready<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    if !a[0].get(c"ok")?.truthy()? {
        return invalid(
            p,
            400,
            &format!("目标目录 git 未就绪: {}", s(a[0].get(c"reason")?)?),
        );
    }
    let rec = record(p)?;
    if (!rec.get(c"worktreePath")?.truthy()? || !rec.get(c"branch")?.truthy()?)
        && !p.get(c"active")?.truthy()?
    {
        mutate(p, "http.relocate-session-planned", |p, _| {
            record(p)?.assign(c"dirId", p.get(c"targetId")?)?;
            record(p)?.assign(c"cliSessionId", null(p)?)?;
            undef(p)
        })?;
        forget(p, c"invalidSessions")?;
        return fields(
            p,
            &[
                ("ok", flag(p, true)?),
                ("cwd", p.get(c"target")?.get(c"path")?),
                ("forced", p.get(c"force")?),
                ("planned", flag(p, true)?),
            ],
        );
    }
    let p = copy(p, &[("session", lookup(p, c"sessions")?)])?;
    let active_check = if p.get(c"force")?.truthy()? {
        null(p)?
    } else {
        function(p, "activeCheck", 0, 0, |p, _| {
            call(
                dep(p, c"getSessionGitRuntime", &[])?,
                c"isWorktreeActive",
                &[p.get(c"id")?],
            )
        })?
    };
    let opts = fields(
        p,
        &[
            ("force", p.get(c"force")?),
            ("active", p.get(c"active")?),
            ("carry", flag(p, p.get(c"opts")?.get(c"carry")?.is_true()?)?),
            ("activeCheck", active_check),
            (
                "beforeRemove",
                function(p, "beforeRemove", 0, 0, |p, _| {
                    async_result(p, || before_remove(p))
                })?,
            ),
        ],
    )?;
    then(
        dep(
            p,
            c"gitRelocateWorktree",
            &[p.get(c"oldDir")?, p.get(c"target")?, rec, opts],
        )?,
        p,
        moved,
    )
}
fn before_remove(p: L<'_>) -> Result<L<'_>> {
    let session = p.get(c"session")?;
    if session.truthy()? {
        dep(
            p,
            c"broadcastTo",
            &[
                session.get(c"clients")?,
                fields(
                    p,
                    &[
                        ("type", text(p, "relocate")?),
                        ("cwd", p.get(c"target")?.get(c"path")?),
                    ],
                )?,
            ],
        )?;
        return then(dep(p, c"stopOutputCapture", &[session])?, p, |p, _| {
            then(
                dep(p, c"tmuxKillSession", &[p.get(c"session")?.get(c"id")?])?,
                p,
                |p, _| {
                    forget(p, c"sessions")?;
                    remove_chat(p)
                },
            )
        });
    }
    remove_chat(p)
}
fn remove_chat(p: L<'_>) -> Result<L<'_>> {
    if p.get(c"force")?.truthy()? {
        let chat = p.get(c"chat")?;
        if chat.truthy()? {
            finish(p, chat, "relocate")?;
        }
        reap(p, "relocate")?;
        if chat.truthy()? {
            dep(
                p,
                c"assignKillReason",
                &[chat.get(c"_activeRunner")?, text(p, "relocate")?],
            )?;
            kill(chat)?;
            close(p)?;
            forget(p, c"chatSessions")?;
        }
    }
    undef(p)
}
fn moved<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let r = a[0];
    if !r.get(c"ok")?.truthy()? {
        return failure(
            p,
            if r.get(c"blocked")?.truthy()? {
                409
            } else {
                500
            },
            r,
        );
    }
    let p = copy(p, &[("relocated", r)])?;
    mutate(p, "http.relocate-session", |p, _| {
        let rec = record(p)?;
        let r = p.get(c"relocated")?;
        rec.assign(c"worktreePath", r.get(c"worktreePath")?)?;
        rec.assign(c"branch", r.get(c"branch")?)?;
        rec.assign(c"dirId", p.get(c"targetId")?)?;
        rec.assign(c"cliSessionId", null(p)?)?;
        undef(p)
    })?;
    forget(p, c"invalidSessions")?;
    if record(p)?.get(c"kind")?.is_string("terminal")? {
        // Only createSession is caught here, not the response continuation.
        let job = async_result(p, || dep(p, c"createSession", &[p.get(c"id")?]))?;
        let job = call(
            resolved(job)?,
            c"then",
            &[
                function(p, "created", 0, 0, |p, _| success(p))?,
                function(p, "failed", 1, 1, |p, a| {
                    failure(p, 500, fields(p, &[("error", a[0].get(c"message")?)])?)
                })?,
            ],
        )?;
        return Ok(job);
    }
    success(p)
}
fn success(p: L<'_>) -> Result<L<'_>> {
    let r = p.get(c"relocated")?;
    fields(
        p,
        &[
            ("ok", flag(p, true)?),
            ("cwd", p.get(c"target")?.get(c"path")?),
            ("forced", p.get(c"force")?),
            ("carried", or(r.get(c"carried")?, null(p)?)?),
            ("operationId", r.get(c"operationId")?),
            ("queueDepth", r.get(c"queueDepth")?),
            ("backup", or(r.get(c"backup")?, null(p)?)?),
        ],
    )
}

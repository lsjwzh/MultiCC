use super::*;
fn visit<'a>(
    ports: L<'a>,
    records: L<'a>,
    phase: &str,
    progress: L<'a>,
    owner: L<'a>,
    run: Action,
) -> Result<L<'a>> {
    call(
        ports,
        c"visitRecords",
        &[
            records,
            text(ports, phase)?,
            progress,
            function(owner, "visit", 1, 1, run)?,
        ],
    )
}
pub(super) fn reconcile<'a>(p: L<'a>, progress: L<'a>) -> Result<L<'a>> {
    let c = fields(
        p,
        &[("p", p), ("progress", progress), ("missing", array(p)?)],
    )?;
    let loaded = visit(
        root(p)?,
        p.get(c"records")?,
        "history",
        progress,
        c,
        |c, a| {
            let r = a[0];
            if r.optional(c"kind")?.is_string("chat")?
                && yes(r, c"taskBoundTaskId")?
                && !yes(r, c"lastWorkAt")?
            {
                let p = c.get(c"p")?;
                let id = r.get(c"id")?;
                let history = p
                    .catch(|| p.get(c"loadHistory")?.call_plain(&[id]))?
                    .unwrap_or(undef(c)?);
                push(
                    c.get(c"missing")?,
                    array_of(c, &[id, inferred(c, r, history)?])?,
                )?;
            }
            undef(c)
        },
    )?;
    let reconciled = then(loaded, c, |c, _| {
        let p = c.get(c"p")?;
        if length(c.get(c"missing")?)? > 0 {
            let update = function(c, "backfill", 1, 1, |c, a| {
                let map = a[0];
                c.get(c"missing")?.for_each(|row| {
                    let r = get(map, row.element(0)?)?;
                    if r.truthy()? && !yes(r, c"lastWorkAt")? {
                        r.assign(c"lastWorkAt", row.element(1)?)?
                    }
                    Ok(())
                })?;
                undef(c)
            })?;
            call(
                p.get(c"persistence")?,
                c"mutate",
                &[text(c, "startup.hibernate-last-work-backfill")?, update],
            )?;
        }
        visit(
            root(p)?,
            p.get(c"records")?,
            "reconcile",
            c.get(c"progress")?,
            p,
            |p, a| {
                let r = a[0];
                if !yes(r, c"taskBoundTaskId")?
                    || !r.get(c"kind")?.is_string("chat")?
                    || yes(r, c"workspaceOwnerSessionId")?
                {
                    return undef(p);
                }
                let st = state(r)?;
                if st == "planned" || st == "awake" {
                    return undef(p);
                }
                if st == "hibernated" {
                    let path = r.get(c"worktreePath")?;
                    if path.string()?.is_some()
                        && call(root(p)?.get(c"path")?, c"isAbsolute", &[path])?.truthy()?
                        && r.get(c"workspaceStateErrorCode")?.nullish()?
                        && !p.get(c"pathExists")?.call_plain(&[r])?.truthy()?
                    {
                        return undef(p);
                    }
                }
                let c = ctx(p, r.get(c"id")?, obj(p)?)?;
                c.set(c"state", text(c, &st)?)?;
                c.set(c"record", r)?;
                then(inspect(c, r)?, c, |c, a| {
                    let seen = a[0];
                    let previous = c.get(c"record")?.get(c"workspaceStateErrorCode")?;
                    let previous = if previous.nullish()? {
                        None
                    } else {
                        Some(s(previous)?)
                    };
                    let state = s(c.get(c"state")?)?;
                    let Some((state, err)) =
                        multicc_core::session_hibernation_reclaimer::startup_reconciliation(
                            &state,
                            previous.as_deref(),
                            yes(seen, c"pathExists")?,
                            !seen.get(c"valid")?.is_false()?,
                            degraded(seen)?,
                        )
                    else {
                        return undef(c);
                    };
                    let err = match err {
                        Some(err) => text(c, err)?,
                        None => null(c)?,
                    };
                    c.set(c"update", text(c, state)?)?;
                    c.set(c"code", err)?;
                    persist(c, "startup.hibernate-reconcile", |c, r| {
                        let state = c.get(c"update")?;
                        r.assign(c"workspaceState", state)?;
                        r.assign(c"workspaceStateErrorCode", c.get(c"code")?)?;
                        if state.is_string("awake")? {
                            r.assign(c"hibernatedAt", null(c)?)?
                        }
                        Ok(())
                    })?;
                    event(c, "reconcile", "success", err)?;
                    undef(c)
                })
            },
        )
    })?;
    then(reconciled, c, |c, _| result(c, true, &[]))
}

fn invalid<'a>(c: L<'a>, why: L<'a>) -> Result<L<'a>> {
    put(
        opts(c)?.get(c"invalidSessions")?,
        c.get(c"session")?.get(c"id")?,
        why,
    )?;
    undef(c)
}
fn increment(c: L<'_>, key: &CStr) -> Result<()> {
    c.set(key, num(c, c.get(key)?.number()? + 1.)?)
}
pub(super) fn init<'a>(ports: L<'a>, o: L<'a>) -> Result<L<'a>> {
    let dirs = o.get(c"directories")?;
    let ordered = list(call(dirs, c"values", &[])?)?;
    let cmp = function(ports, "createdOrder", 2, 2, |p, a| {
        let left = string(fallback(a[0].get(c"createdAt")?, "".into())?)?;
        let right = string(fallback(a[1].get(c"createdAt")?, "".into())?)?;
        let _ = p;
        call(left, c"localeCompare", &[right])
    })?;
    call(ordered, c"sort", &[cmp])?;
    let seen = set(ports)?;
    let duplicates = set(ports)?;
    ordered.for_each(|dir| {
        let path = o.get(c"realPathOf")?.call_plain(&[dir.get(c"path")?])?;
        if has(seen, path)? {
            call(duplicates, c"add", &[dir.get(c"id")?])?;
        } else {
            call(seen, c"add", &[path])?;
        }
        Ok(())
    })?;
    let c = fields(
        ports,
        &[
            ("ports", ports),
            ("opts", o),
            ("duplicates", duplicates),
            ("built", num(ports, 0.)?),
            ("deferred", num(ports, 0.)?),
        ],
    )?;
    let visited = visit(
        ports,
        o.get(c"records")?,
        "worktrees",
        o.get(c"onProgress")?,
        c,
        one_worktree,
    )?;
    then(visited, c, |c, _| {
        let o = opts(c)?;
        let built = c.get(c"built")?;
        let invalid = o.get(c"invalidSessions")?.get(c"size")?;
        if built.positive()? || yes(c, c"deferred")? || invalid.positive()? {
            o.get(c"saveDirectories")?.call_plain(&[])?;
            o.get(c"saveSessions")?
                .call_plain(&[text(c, "startup.worktree-migration")?])?;
        }
        let log = with_default(o.get(c"log")?, c.global()?.get(c"console")?)?;
        let fun = log.get(c"log")?;
        if !fun.nullish()? {
            fun.call(
                log,
                &[text(
                    c,
                    &format!(
                        "[multicc] worktrees: {} built, {} session(s) invalid",
                        s(built)?,
                        s(invalid)?
                    ),
                )?],
            )?;
        }
        fields(c, &[("built", built), ("invalid", invalid)])
    })
}
fn one_worktree<'a>(c: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let session = a[0];
    let o = opts(c)?;
    let typ = session.get(c"type")?;
    if typ.is_string("aux")?
        || session.get(c"id")?.equals(o.get(c"auxSessionId")?)?
        || typ.is_string("gateway")?
        || yes(session, c"loginFlow")?
        || yes(session, c"workspaceOwnerSessionId")?
        || matches!(
            state(session)?.as_str(),
            "planned" | "hibernated" | "hibernating"
        )
    {
        return undef(c);
    }
    c.set(c"session", session)?;
    let dir = get(o.get(c"directories")?, session.get(c"dirId")?)?;
    if !dir.truthy()? {
        return invalid(c, text(c, "no directory")?);
    }
    if has(c.get(c"duplicates")?, dir.get(c"id")?)? {
        return invalid(c, text(c, "duplicate directory path")?);
    }
    if o.get(c"isHomeOrAbove")?
        .call_plain(&[dir.get(c"path")?])?
        .truthy()?
    {
        return invalid(c, text(c, "directory is $HOME or above")?);
    }
    let exists = with_default(o.get(c"existsSync")?, root(c)?.get(c"existsSync")?)?;
    if yes(session, c"worktreePath")?
        && exists
            .call_plain(&[session.get(c"worktreePath")?])?
            .truthy()?
    {
        return undef(c);
    }
    c.set(c"dir", dir)?;
    then(
        o.get(c"ensureDirGitReady")?.call_plain(&[dir])?,
        c,
        |c, a| {
            if !yes(a[0], c"ok")? {
                return invalid(
                    c,
                    cat(
                        c,
                        &[text(c, "git not ready: ")?, string(a[0].get(c"reason")?)?],
                    )?,
                );
            }
            let session = c.get(c"session")?;
            let dir = c.get(c"dir")?;
            let o = opts(c)?;
            let create = async_result(c, || {
                let args = obj(c)?;
                if yes(session, c"taskBoundTaskId")? && yes(session, c"branch")? {
                    args.set(c"requireExistingBranch", flag(c, true)?)?
                }
                o.get(c"addWorktree")?.call_plain(&[
                    dir.get(c"path")?,
                    session.get(c"id")?,
                    dir.get(c"baseBranch")?,
                    args,
                ])
            })?;
            let created = then(create, c, |c, a| {
                let session = c.get(c"session")?;
                let o = opts(c)?;
                let out = a[0];
                session.assign(c"worktreePath", out.get(c"worktreePath")?)?;
                session.assign(c"branch", out.get(c"branch")?)?;
                increment(c, c"built")?;
                if session.get(c"kind")?.is_string("terminal")? {
                    return then(
                        o.get(c"tmuxHasSession")?
                            .call_plain(&[session.get(c"id")?])?,
                        c,
                        |c, a| {
                            if a[0].truthy()? {
                                opts(c)?
                                    .get(c"tmuxKillSession")?
                                    .call_plain(&[c.get(c"session")?.get(c"id")?])
                            } else {
                                undef(c)
                            }
                        },
                    );
                }
                undef(c)
            })?;
            recover(created, c, |c, a| {
                let err = a[0];
                let session = c.get(c"session")?;
                if err
                    .optional(c"code")?
                    .is_string("WORKTREE_BRANCH_MISSING")?
                    && session.get(c"kind")?.is_string("chat")?
                    && yes(session, c"taskBoundTaskId")?
                    && yes(session, c"branch")?
                {
                    session.assign(c"workspaceState", text(c, "hibernated")?)?;
                    session.assign(
                        c"workspaceStateErrorCode",
                        safe_code(c, err, "hibernate_failed")?,
                    )?;
                    increment(c, c"deferred")?;
                    undef(c)
                } else {
                    invalid(
                        c,
                        cat(
                            c,
                            &[
                                text(c, "worktree create failed: ")?,
                                safe_code(c, err, "git_error")?,
                            ],
                        )?,
                    )
                }
            })
        },
    )
}

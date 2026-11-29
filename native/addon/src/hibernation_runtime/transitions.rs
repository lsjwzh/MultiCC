use super::*;

fn set_state(r: L<'_>, state: &str, code: L<'_>) -> Result<()> {
    r.assign(c"workspaceState", text(r, state)?)?;
    r.assign(c"workspaceStateErrorCode", code)
}
fn git_call<'a>(c: L<'a>, method: &CStr) -> Result<L<'a>> {
    let p = c.get(c"p")?;
    let r = c.get(c"record")?;
    let d = get(p.get(c"directories")?, r.get(c"dirId")?)?;
    call(p.get(c"git")?, method, &[d, r])
}
fn runtime_port<'a>(c: L<'a>, name: &CStr, r: L<'a>) -> Result<L<'a>> {
    c.get(c"p")?.get(name)?.call_plain(&[c.get(c"id")?, r])
}
pub(super) fn wake<'a>(c: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let r = record(c)?;
    if !r.truthy()? {
        return code(c, "session_not_found");
    }
    c.set(c"record", r)?;
    then(inspect(c, r)?, c, |c, a| {
        let r = c.get(c"record")?;
        let seen = a[0];
        let p = c.get(c"p")?;
        if state(r)? == "awake" && yes(seen, c"pathExists")? && !seen.get(c"valid")?.is_false()? {
            let e = r.get(c"workspaceStateErrorCode")?;
            if e.is_string("workspace_branch_mismatch")?
                || e.is_string("workspace_worktree_unregistered")?
            {
                persist(c, "runtime.workspace.degraded-cleared", |c, r| {
                    r.assign(c"workspaceStateErrorCode", null(c)?)
                })?;
            }
            return result(c, true, &[("already", flag(c, true)?)]);
        }
        if let Some(err) = degraded(seen)? {
            let err = text(c, err)?;
            c.set(c"code", err)?;
            persist(c, "runtime.workspace.degraded", |c, r| {
                set_state(r, "awake", c.get(c"code")?)
            })?;
            p.get(c"updateChatCwd")?
                .call_plain(&[c.get(c"id")?, r.get(c"worktreePath")?])?;
            event(c, "thaw", "degraded", err)?;
            return result(
                c,
                true,
                &[
                    ("already", flag(c, true)?),
                    ("degraded", flag(c, true)?),
                    ("code", err),
                ],
            );
        }
        persist(c, "runtime.thaw.preparing", |c, r| {
            set_state(r, "thawing", null(c)?)
        })?;
        let work = then(async_result(c, || git_call(c, c"thaw"))?, c, |c, a| {
            let out = a[0];
            c.set(c"out", out)?;
            persist(c, "runtime.thaw.complete", |c, r| {
                let out = c.get(c"out")?;
                r.assign(c"workspaceState", text(c, "awake")?)?;
                for k in [c"worktreePath", c"branch"] {
                    let v = out.get(k)?;
                    r.assign(k, if v.truthy()? { v } else { r.get(k)? })?
                }
                r.assign(c"hibernatedAt", null(c)?)?;
                r.assign(
                    c"workspaceStateErrorCode",
                    or(out.optional(c"sync")?.optional(c"code")?, null(c)?)?,
                )
            })?;
            c.get(c"p")?
                .get(c"updateChatCwd")?
                .call_plain(&[c.get(c"id")?, record(c)?.get(c"worktreePath")?])?;
            let sync = out.get(c"sync")?;
            if sync.truthy()? {
                event(
                    c,
                    "sync",
                    if yes(sync, c"ok")? { "success" } else { "skip" },
                    or(sync.get(c"code")?, null(c)?)?,
                )?
            }
            event(c, "thaw", "success", null(c)?)?;
            result(c, true, &[("thawed", flag(c, true)?)])
        })?;
        recover(work, c, |c, a| {
            let err = safe_code(c, a[0], "thaw_failed")?;
            c.set(c"code", err)?;
            persist(c, "runtime.thaw.failed", |c, r| {
                set_state(r, "hibernated", c.get(c"code")?)
            })?;
            event(c, "thaw", "failure", err)?;
            result(
                c,
                false,
                &[("code", err), ("workspaceUnavailable", flag(c, true)?)],
            )
        })
    })
}

fn verdict<'a>(c: L<'a>, blockers: L<'a>) -> Result<L<'a>> {
    let p = c.get(c"p")?;
    let o = opts(c)?;
    eligibility(
        c,
        c.get(c"record")?,
        fields(
            c,
            &[
                ("nowMs", now(p)?),
                ("idleMs", c.get(c"idle")?),
                ("allowTypes", o.get(c"allowTypes")?),
                ("blockers", blockers),
            ],
        )?,
    )
}
fn skip<'a>(c: L<'a>, reason: L<'a>) -> Result<L<'a>> {
    event(c, "hibernate", "skip", reason)?;
    result(c, false, &[("skipped", flag(c, true)?), ("code", reason)])
}
pub(super) fn hibernate<'a>(c: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let r = record(c)?;
    if !r.truthy()? {
        return code(c, "session_not_found");
    }
    if state(r)? == "hibernated" {
        return result(c, true, &[("already", flag(c, true)?)]);
    }
    c.set(c"record", r)?;
    let o = opts(c)?;
    c.set(
        c"idle",
        num(c, override_idle(c.get(c"p")?, o, yes(o, c"ignoreIdle")?)?)?,
    )?;
    let first = verdict(c, array(c)?)?;
    if !yes(o, c"eligibilityChecked")? && !yes(first, c"eligible")? {
        return skip(
            c,
            or(first.get(c"reasons")?.element(0)?, text(c, "ineligible")?)?,
        );
    }
    then(runtime_port(c, c"inspectBlockers", r)?, c, |c, a| {
        let blockers = a[0];
        let v = verdict(c, blockers)?;
        if !yes(v, c"eligible")? {
            return skip(
                c,
                or(v.get(c"reasons")?.element(0)?, text(c, "ineligible")?)?,
            );
        }
        if length(blockers)? > 0 {
            return skip(c, blockers.element(0)?);
        }
        persist(c, "runtime.hibernate.preparing", |c, r| {
            set_state(r, "hibernating", null(c)?)
        })?;
        let close = async_result(c, || runtime_port(c, c"closePersistent", c.get(c"record")?))?;
        let recheck = then(close, c, |c, _| {
            runtime_port(c, c"inspectBlockers", c.get(c"record")?)
        })?;
        let detach = then(recheck, c, |c, a| {
            if length(a[0])? > 0 {
                return Err(coded(
                    c,
                    "session became active while preparing",
                    text(c, "hibernate_became_active")?,
                )?);
            }
            git_call(c, c"detach")
        })?;
        let work = then(detach, c, |c, a| {
            c.set(c"out", a[0])?;
            persist(c, "runtime.hibernate.complete", |c, r| {
                let out = c.get(c"out")?;
                let p = c.get(c"p")?;
                r.assign(c"workspaceState", text(c, "hibernated")?)?;
                r.assign(c"hibernatedAt", clock(p)?)?;
                r.assign(c"hibernateSnapshot", or(out.get(c"snapshot")?, null(c)?)?)?;
                let audit = out.get(c"removedUnknownIgnored")?;
                if audit.is_array()? && length(audit)? > 0 {
                    r.assign(
                        c"hibernateRemovedIgnored",
                        fields(c, &[("at", clock(p)?), ("entries", audit)])?,
                    )?;
                }
                r.assign(c"workspaceStateErrorCode", null(c)?)
            })?;
            event(c, "hibernate", "success", null(c)?)?;
            result(c, true, &[("hibernated", flag(c, true)?)])
        })?;
        recover(work, c, |c, a| {
            c.set(c"code", safe_code(c, a[0], "hibernate_failed")?)?;
            let seen = recover(inspect(c, c.get(c"record")?)?, c, |c, _| {
                fields(
                    c,
                    &[
                        ("pathExists", flag(c, true)?),
                        ("branchExists", flag(c, true)?),
                    ],
                )
            })?;
            then(seen, c, |c, a| {
                let detached = !yes(a[0], c"pathExists")? && yes(a[0], c"branchExists")?;
                c.set(c"detached", flag(c, detached)?)?;
                persist(c, "runtime.hibernate.failed", |c, r| {
                    let detached = yes(c, c"detached")?;
                    r.assign(
                        c"workspaceState",
                        text(c, if detached { "hibernated" } else { "awake" })?,
                    )?;
                    if detached && !yes(r, c"hibernatedAt")? {
                        r.assign(c"hibernatedAt", clock(c.get(c"p")?)?)?
                    }
                    r.assign(c"workspaceStateErrorCode", c.get(c"code")?)
                })?;
                let err = c.get(c"code")?;
                event(c, "hibernate", "failure", err)?;
                let logger = c.get(c"p")?.get(c"logger")?;
                let warn = logger.get(c"warn")?;
                if !warn.nullish()? {
                    warn.call(
                        logger,
                        &[
                            text(c, "session_hibernation_failed")?,
                            fields(c, &[("sessionId", c.get(c"id")?), ("code", err)])?,
                        ],
                    )?;
                }
                result(
                    c,
                    false,
                    &[("code", err), ("hibernated", flag(c, detached)?)],
                )
            })
        })
    })
}

fn matches(c: L<'_>, r: L<'_>) -> Result<bool> {
    let x = opts(c)?;
    Ok(r.truthy()?
        && r.get(c"taskBoundTaskId")?.equals(x.get(c"id")?)?
        && r.get(c"dirId")?.equals(x.get(c"dirId")?)?
        && !yes(r, c"workspaceOwnerSessionId")?
        && r.get(c"worktreePath")?.equals(x.get(c"worktreePath")?)?
        && r.get(c"branch")?.equals(x.get(c"branch")?)?)
}
fn changed(c: L<'_>) -> Result<napi::Error> {
    coded(c, "workspace changed", text(c, "workspace_changed")?)
}
fn blocked<'a>(c: L<'a>, array: L<'a>) -> Result<L<'a>> {
    result(
        c,
        false,
        &[("blocked", flag(c, true)?), ("code", array.element(0)?)],
    )
}
fn inspect_after(c: L<'_>) -> Result<L<'_>> {
    recover(inspect(c, record(c)?)?, c, |c, _| null(c))
}
fn actual_state<'a>(c: L<'a>, seen: L<'a>) -> Result<L<'a>> {
    if !seen.truthy()? {
        text(c, "hibernating")
    } else if yes(seen, c"pathExists")? {
        c.get(c"previous")
    } else {
        text(c, "hibernated")
    }
}
pub(super) fn merged<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let c = ctx(p, a[0], a[1])?;
    c.set(c"remove", a[2])?;
    c.set(c"complete", a[3])?;
    serialized(c, a[0], |c, _| {
        let r = record(c)?;
        if !matches(c, r)? {
            return code(c, "workspace_changed");
        }
        c.set(c"record", r)?;
        then(runtime_port(c, c"inspectBlockers", r)?, c, |c, a| {
            if length(a[0])? > 0 {
                return blocked(c, a[0]);
            }
            let r = c.get(c"record")?;
            c.set(c"previous", text(c, &state(r)?)?)?;
            persist(c, "runtime.task-worktree-cleanup.preparing", |c, r| {
                if !matches(c, r)? {
                    return Err(changed(c)?);
                }
                r.assign(c"workspaceState", text(c, "hibernating")?)
            })?;
            let close = async_result(c, || runtime_port(c, c"closePersistent", r))?;
            let recheck = then(close, c, |c, _| {
                let r = record(c)?;
                if !matches(c, r)? {
                    return Err(changed(c)?);
                }
                runtime_port(c, c"inspectBlockers", r)
            })?;
            let removal = then(recheck, c, |c, a| {
                if length(a[0])? > 0 {
                    blocked(c, a[0])
                } else {
                    c.get(c"remove")?.call_plain(&[])
                }
            })?;
            let removal = recover(removal, c, |c, a| {
                c.set(c"cause", a[0])?;
                then(inspect_after(c)?, c, |c, a| {
                    c.set(c"seen", a[0])?;
                    persist(c, "runtime.task-worktree-cleanup.failed", |c, r| {
                        if matches(c, r)? {
                            r.assign(c"workspaceState", actual_state(c, c.get(c"seen")?)?)?
                        }
                        Ok(())
                    })?;
                    Err(c.get(c"cause")?.throw_error())
                })
            })?;
            then(removal, c, |c, a| {
                let out = a[0];
                c.set(c"out", out)?;
                let removed = yes(out, c"ok")? && yes(out, c"removed")?;
                c.set(c"removed", flag(c, removed)?)?;
                if removed {
                    return finish_merged(c, null(c)?);
                }
                then(inspect_after(c)?, c, |c, a| finish_merged(c, a[0]))
            })
        })
    })
}
fn finish_merged<'a>(c: L<'a>, seen: L<'a>) -> Result<L<'a>> {
    c.set(c"seen", seen)?;
    persist(c, "runtime.task-worktree-cleanup.complete", |c, r| {
        if !matches(c, r)? {
            return Err(changed(c)?);
        }
        let removed = yes(c, c"removed")?;
        let state = if removed {
            text(c, "hibernated")?
        } else {
            actual_state(c, c.get(c"seen")?)?
        };
        r.assign(c"workspaceState", state)?;
        if state.is_string("hibernated")? {
            r.assign(c"hibernatedAt", clock(c.get(c"p")?)?)?
        }
        if removed {
            r.assign(c"workspaceStateErrorCode", null(c)?)?
        }
        Ok(())
    })?;
    if yes(c, c"removed")? {
        event(c, "hibernate", "success", null(c)?)?
    }
    let callback = c.get(c"complete")?;
    let out = c.get(c"out")?;
    if callback.undefined()? {
        Ok(out)
    } else {
        callback.call_plain(&[out])
    }
}
pub(super) fn admit<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(p, || {
        let id = a[0];
        let owner = or(
            get(p.get(c"records")?, id)?.optional(c"workspaceOwnerSessionId")?,
            id,
        )?;
        let c = ctx(p, owner, obj(p)?)?;
        c.set(c"sessionId", id)?;
        c.set(c"admission", a[1])?;
        serialized(c, owner, |c, _| {
            then(wake(c, &mut [])?, c, |c, a| {
                if !yes(a[0], c"ok")? {
                    return Ok(a[0]);
                }
                then(c.get(c"admission")?.call_plain(&[])?, c, |c, a| {
                    if a[0].truthy()? && !a[0].get(c"ok")?.is_false()? {
                        touch(
                            ctx(c.get(c"p")?, c.get(c"sessionId")?, obj(c)?)?,
                            "runtime.hibernate.admission",
                        )?
                    }
                    Ok(a[0])
                })
            })
        })
    })
}
pub(super) fn delivery<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(p, || {
        let c = ctx(p, a[0], obj(p)?)?;
        then(call(p.get(c"coord")?, c"acquire", &[a[0]])?, c, |c, a| {
            c.set(c"release", a[0])?;
            let awake = recover(async_result(c, || wake(c, &mut []))?, c, |c, a| {
                c.get(c"release")?.call_plain(&[])?;
                Err(a[0].throw_error())
            })?;
            then(awake, c, |c, a| {
                if !yes(a[0], c"ok")? {
                    c.get(c"release")?.call_plain(&[])?;
                    return Err(coded(
                        c,
                        "session workspace could not be restored",
                        a[0].get(c"code")?,
                    )?);
                }
                defaulted_methods(
                    c,
                    &[("complete", 0, 1, |c, a| {
                        async_result(c, || {
                            if yes(c, c"completed")? {
                                return undef(c);
                            }
                            c.set(c"completed", flag(c, true)?)?;
                            let run = (|| -> Result<()> {
                                let outcome = default_object(a[0])?;
                                if yes(outcome, c"accepted")? && yes(outcome, c"durable")? {
                                    touch(c, "runtime.hibernate.delivery")?
                                }
                                Ok(())
                            })();
                            // Rust errors may carry a pending JS exception. Preserve it while releasing.
                            let failure = match run {
                                Ok(()) => None,
                                Err(e) => Some(caught_value(c, e)?),
                            };
                            c.get(c"release")?.call_plain(&[])?;
                            if let Some(e) = failure {
                                return Err(e.throw_error());
                            }
                            undef(c)
                        })
                    })],
                )?
                .freeze()
            })
        })
    })
}

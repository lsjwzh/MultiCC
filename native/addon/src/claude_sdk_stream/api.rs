use super::*;
fn session<'a>(f: L<'a>, name: L<'a>) -> Result<L<'a>> {
    call(f.get(c"sessions")?, c"get", &[name])
}
fn ensure<'a>(f: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let s = session(f, a[0])?;
    let cfg = a[1];
    if s.truthy()? {
        s.set(c"nextCfg", cfg)?;
        return Ok(s);
    }
    let s = fields(
        f,
        &[
            ("factory", f),
            ("cfg", cfg),
            ("nextCfg", cfg),
            ("started", flag(f, cfg.get(c"resume")?.is_true()?)?),
            ("queue", array(f)?),
            ("current", null(f)?),
            ("run", null(f)?),
            ("disposed", flag(f, false)?),
            ("recycling", flag(f, false)?),
        ],
    )?;
    call(f.get(c"sessions")?, c"set", &[a[0], s])?;
    Ok(s)
}
fn send<'a>(f: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let s = session(f, a[0])?;
    if !s.truthy()? || yes(s, c"disposed")? {
        return call(
            f.global()?.get(c"Promise")?,
            c"reject",
            &[error_value(f, "SDK stream session not ensured")?],
        );
    }
    let item = fields(
        f,
        &[
            ("state", s),
            ("name", a[0]),
            ("text", a[1]),
            ("onEvent", a[2]),
            ("onTiming", default_object(a[3])?.get(c"onTiming")?),
            ("cfg", s.get(c"nextCfg")?),
            ("eventCount", num(f, 0.)?),
            ("resumeRecoveryAttempt", num(f, 0.)?),
            ("epoch", num(f, 0.)?),
        ],
    )?;
    f.global()?
        .get(c"Promise")?
        .construct(&[function(item, "enqueue", 2, 2, |item, a| {
            item.set(c"resolve", a[0])?;
            item.set(c"reject", a[1])?;
            let s = item.get(c"state")?;
            call(s.get(c"queue")?, c"push", &[item])?;
            let p = then(
                call(
                    s.get(c"factory")?.get(c"closing")?,
                    c"get",
                    &[item.get(c"name")?],
                )?,
                s,
                |s, _| lifecycle::pump(s),
            )?;
            recover(p, item, |item, a| call(item, c"reject", a))?;
            undef(item)
        })?])
}
fn cancel<'a>(f: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let s = session(f, a[0])?;
    if !s.truthy()? {
        return undef(f);
    }
    call(s.get(c"queue")?, c"splice", &[num(f, 0.)?])?.for_each(|q| {
        call(q, c"reject", &[interrupted(f)?])?;
        Ok(())
    })?;
    let item = s.get(c"current")?;
    if !item.truthy()? || yes(item, c"cancelled")? {
        return undef(f);
    }
    let owner = ctx(s, s.get(c"run")?, item)?;
    if yes(item.optional(c"hold")?, c"held")? {
        let hold = item.get(c"hold")?;
        call(hold, c"interruptInjections", &[])?;
        owner.set(c"result", call(hold, c"flush", &[])?)?;
        ignored(owner, || {
            then(lifecycle::stop(s)?, owner, |f, _| {
                settle(
                    f.get(c"state")?,
                    f.get(c"item")?,
                    null(f)?,
                    f.get(c"result")?,
                )?;
                undef(f)
            })
        })?;
        return undef(s);
    }
    set(item, c"cancelled", true)?;
    let callback = function(owner, "cancelStopped", 0, 0, |f, _| {
        ignored(f, || {
            then(lifecycle::stop(f.get(c"state")?)?, f, |f, _| {
                settle(
                    f.get(c"state")?,
                    f.get(c"item")?,
                    interrupted(f)?,
                    undef(f)?,
                )?;
                undef(f)
            })
        })?;
        undef(f)
    })?;
    owner.set(c"stop", callback)?;
    item.set(
        c"cancelTimer",
        timeout(
            f,
            callback,
            null_default(s.get(c"cfg")?.get(c"interruptTimeoutMs")?, V::Number(3000.))?,
            false,
        )?,
    )?;
    let run = s.get(c"run")?;
    if yes(run, c"lane")? && yes(item, c"sent")? && !yes(item, c"finishing")? {
        let interrupt = call(run.get(c"lane")?, c"interrupt", &[])?;
        item.set(c"interrupt", interrupt)?;
        recover(interrupt, owner, |f, _| call(f, c"stop", &[]))?;
    }
    undef(s)
}
fn close<'a>(f: L<'a>, name: L<'a>) -> Result<L<'a>> {
    let s = session(f, name)?;
    if !s.truthy()? {
        return resolved(call(f.get(c"closing")?, c"get", &[name])?);
    }
    set(s, c"disposed", true)?;
    call(f.get(c"sessions")?, c"delete", &[name])?;
    clear_idle(s)?;
    call(s.get(c"queue")?, c"splice", &[num(f, 0.)?])?.for_each(|q| {
        call(q, c"reject", &[interrupted(f)?])?;
        Ok(())
    })?;
    let done = then(lifecycle::stop(s)?, s, |s, _| {
        if yes(s, c"current")? {
            settle(s, s.get(c"current")?, interrupted(s)?, undef(s)?)?;
        }
        undef(s)
    })?;
    call(f.get(c"closing")?, c"set", &[name, done])?;
    let owner = fields(f, &[("factory", f), ("name", name), ("done", done)])?;
    ignored(f, || {
        finalizer(done, owner, |f, _| {
            let closing = f.get(c"factory")?.get(c"closing")?;
            let name = f.get(c"name")?;
            if call(closing, c"get", &[name])?.equals(f.get(c"done")?)? {
                call(closing, c"delete", &[name])?;
            }
            undef(f)
        })
    })?;
    Ok(done)
}
fn wait_close<'a>(f: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(f, || {
        let closing = f.get(c"closing")?;
        let owner = fields(
            f,
            &[
                ("hadProcess", call(closing, c"has", &[a[0]])?),
                (
                    "ms",
                    with_default(default_object(a[1])?.get(c"timeoutMs")?, num(f, 5000.)?)?,
                ),
            ],
        )?;
        let deadline = f.global()?.get(c"Promise")?.construct(&[function(
            owner,
            "deadline",
            2,
            2,
            |o, a| {
                o.set(c"reject", a[1])?;
                o.set(
                    c"timer",
                    timeout(
                        o,
                        function(o, "closeTimeout", 0, 0, |o, _| {
                            let e =
                                error_value(o, "SDK process did not exit before cleanup deadline")?;
                            e.set(c"code", text(o, "CHAT_STREAM_CLOSE_TIMEOUT")?)?;
                            call(o, c"reject", &[e])
                        })?,
                        o.get(c"ms")?,
                        false,
                    )?,
                )?;
                undef(o)
            },
        )?])?;
        let race = call(
            f.global()?.get(c"Promise")?,
            c"race",
            &[list(
                f,
                &[resolved(call(closing, c"get", &[a[0]])?)?, deadline],
            )?],
        )?;
        let p = then(race, owner, |o, _| {
            fields(
                o,
                &[
                    ("closed", flag(o, true)?),
                    ("hadProcess", o.get(c"hadProcess")?),
                ],
            )
        })?;
        finalizer(p, owner, |o, _| {
            call(o.global()?, c"clearTimeout", &[o.get(c"timer")?])
        })
    })
}
fn status<'a>(f: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let s = session(f, a[0])?;
    if !s.truthy()? {
        return null(f);
    }
    fields(
        f,
        &[
            ("alive", flag(f, alive(s.get(c"run")?)?)?),
            (
                "busy",
                flag(
                    f,
                    yes(s, c"current")? || yes(s, c"stopping")? || yes(s, c"pumping")?,
                )?,
            ),
            ("queued", s.get(c"queue")?.get(c"length")?),
            ("started", s.get(c"started")?),
            (
                "pid",
                fallback(
                    s.optional(c"run")?.optional(c"lane")?.optional(c"pid")?,
                    V::Null,
                )?,
            ),
            ("backgroundActive", flag(f, bg(s)?)?),
            ("recycling", flag(f, yes(s, c"stopping")?)?),
            ("recycleRequested", flag(f, yes(s, c"recycleRequested")?)?),
            ("backend", text(f, "native")?),
        ],
    )
}
fn recycle<'a>(f: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let s = session(f, a[0])?;
    let known = s.truthy()?;
    let applied = if !known {
        "unknown-session"
    } else if !yes(s, c"run")? {
        "not-running"
    } else {
        set(s, c"recycleRequested", true)?;
        if yes(s, c"current")? || yes(s, c"pumping")? || yes(s, c"stopping")? {
            "deferred-boundary"
        } else if bg(s)? {
            "deferred-background"
        } else {
            ignored(s, || lifecycle::pump(s))?;
            "now"
        }
    };
    fields(
        f,
        &[("ok", flag(f, known)?), ("applied", text(f, applied)?)],
    )
}
fn output<'a>(f: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let p = async_result(f, || {
        let run = session(f, a[0])?.optional(c"run")?;
        let id = string(fallback(a[1], "".into())?)?;
        if !run.truthy()? || !alive(run)? || !id.truthy()? {
            return null(f);
        }
        then(
            call(run.get(c"lane")?, c"getTaskOutput", &[id])?,
            f,
            |f, a| {
                let r = json_call(f, c"parse", a[0])?;
                if !r.truthy()? || !object(r)? {
                    return null(f);
                }
                let bytes = f
                    .global()?
                    .get(c"Number")?
                    .call_plain(&[r.get(c"total_bytes")?])?;
                fields(
                    f,
                    &[
                        (
                            "output",
                            string(null_default(r.get(c"output")?, "".into())?)?,
                        ),
                        ("totalBytes", fallback(bytes, V::Number(0.))?),
                        ("truncated", flag(f, r.get(c"truncated")?.is_true()?)?),
                    ],
                )
            },
        )
    })?;
    recover(p, f, |f, _| null(f))
}
fn stop_task<'a>(f: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let p = async_result(f, || {
        let run = session(f, a[0])?.optional(c"run")?;
        let id = string(fallback(a[1], "".into())?)?;
        if !run.truthy()? || !alive(run)? || !id.truthy()? {
            return flag(f, false);
        }
        then(call(run.get(c"lane")?, c"stopTask", &[id])?, f, |f, _| {
            flag(f, true)
        })
    })?;
    recover(p, f, |f, _| flag(f, false))
}
fn refused<'a>(f: L<'a>, reason: L<'a>) -> Result<L<'a>> {
    fields(f, &[("delivered", flag(f, false)?), ("reason", reason)])
}
fn inject<'a>(f: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(f, || {
        let s = session(f, a[0])?;
        let item = s.optional(c"current")?;
        let run = s.optional(c"run")?;
        if !item.truthy()?
            || !yes(item, c"sent")?
            || yes(item, c"finishing")?
            || yes(item, c"cancelled")?
            || !alive(run)?
        {
            return refused(f, text(f, "no_held_turn")?);
        }
        let hold = item.optional(c"hold")?;
        if !hold.truthy()? || !yes(hold, c"held")? {
            return refused(f, text(f, "not_held")?);
        }
        let id = string(null_default(a[2], "".into())?)?;
        let registration = call(hold, c"beginInjection", &[id, port(s, c"randomUUID", &[])?])?;
        let action = registration.optional(c"action")?;
        if action.is_string("refuse")? {
            return refused(f, fallback(registration.get(c"reason")?, "refused".into())?);
        }
        let owner = fields(
            f,
            &[
                ("hold", hold),
                ("id", id),
                ("uuid", registration.optional(c"uuid")?),
            ],
        )?;
        let reply = fields(
            f,
            &[
                ("delivered", flag(f, true)?),
                ("identity", id),
                ("uuid", registration.optional(c"uuid")?),
                (
                    "acknowledgeHistory",
                    function(owner, "acknowledgeHistory", 0, 0, |f, _| {
                        call(
                            f.get(c"hold")?,
                            c"acknowledgeHistory",
                            &[f.get(c"id")?, f.get(c"uuid")?],
                        )
                    })?,
                ),
            ],
        )?;
        owner.set(c"reply", reply)?;
        if action.is_string("append_only")? {
            set(reply, c"appendOnly", true)?;
            return Ok(reply);
        }
        if !action.is_string("write")? {
            return refused(f, text(f, "refused")?);
        }
        let sent = async_result(owner, || {
            call(
                run.get(c"lane")?,
                c"sendUser",
                &[user(s, string(a[1])?, registration.get(c"uuid")?)?],
            )
        })?;
        let sent = then(sent, owner, |f, _| {
            call(
                f.get(c"hold")?,
                c"confirmInjection",
                &[f.get(c"id")?, f.get(c"uuid")?],
            )?;
            f.get(c"reply")
        })?;
        recover(sent, owner, |f, _| {
            call(f.get(c"hold")?, c"abortInjection", &[f.get(c"id")?])?;
            refused(f, text(f, "write_failed")?)
        })
    })
}
fn held<'a>(f: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let s = session(f, a[0])?;
    let hold = s.optional(c"current")?.optional(c"hold")?;
    let id = string(null_default(a[1], "".into())?)?;
    fields(
        f,
        &[
            ("held", flag(f, yes(hold, c"held")?)?),
            (
                "historyPending",
                flag(f, opt(hold, c"historyPending", &[id])?.truthy()?)?,
            ),
            (
                "historyWritten",
                flag(f, opt(hold, c"historyWritten", &[id])?.truthy()?)?,
            ),
            ("alive", flag(f, alive(s.optional(c"run")?)?)?),
            ("attributable", flag(f, true)?),
            (
                "stale",
                flag(
                    f,
                    if s.truthy()? {
                        let cfg = if yes(s, c"nextCfg")? {
                            s.get(c"nextCfg")?
                        } else {
                            s.get(c"cfg")?
                        };
                        stale(s, s.get(c"run")?, cfg)?.get(c"stale")?.is_true()?
                    } else {
                        false
                    },
                )?,
            ),
            (
                "contract",
                null_default(s.optional(c"run")?.optional(c"contract")?, V::Null)?,
            ),
        ],
    )
}
pub(super) fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let opts = default_object(a[0])?;
    let f = fields(
        p,
        &[
            ("ports", p),
            ("binary", opts.get(c"binary")?),
            (
                "binaryArgs",
                with_default(opts.get(c"binaryArgs")?, array(p)?)?,
            ),
            ("sessions", p.global()?.get(c"Map")?.construct(&[])?),
            ("closing", p.global()?.get(c"Map")?.construct(&[])?),
        ],
    )?;
    f.set(
        c"createLane",
        with_default(
            opts.get(c"createLane")?,
            function(p, "createLane", 1, 1, |p, a| {
                p.get(c"RustClaudeLane")?.construct(a)
            })?,
        )?,
    )?;
    let api = defaulted_methods(
        f,
        &[
            ("ensure", 2, 2, ensure),
            ("send", 3, 4, send),
            ("cancel", 1, 1, cancel),
            ("close", 1, 1, |f, a| close(f, a[0])),
            ("closeAndWait", 2, 2, |f, a| {
                close(f, a[0])?;
                wait_close(f, a)
            }),
            ("waitForClose", 1, 2, wait_close),
            ("status", 1, 1, status),
            ("recycle", 1, 1, recycle),
            ("getTaskOutput", 2, 2, output),
            ("stopTask", 2, 2, stop_task),
            ("injectHeldTurn", 3, 3, inject),
            ("heldTurn", 2, 2, held),
            ("isAlive", 1, 1, |f, a| {
                flag(f, alive(session(f, a[0])?.optional(c"run")?)?)
            }),
            ("isClosing", 1, 1, |f, a| {
                call(f.get(c"closing")?, c"has", &[a[0]])
            }),
            ("releaseWriterLease", 1, 1, |f, a| {
                let s = session(f, a[0])?;
                let run = s.optional(c"run")?;
                let token = run.optional(c"writerLeaseToken")?;
                if !run.truthy()? || !token.truthy()? {
                    return flag(f, false);
                }
                run.set(c"writerLeaseToken", null(f)?)?;
                safe(s.get(c"cfg")?, c"releaseWriter", &[token])?;
                flag(f, true)
            }),
            ("acquireWriterLease", 1, 1, |f, a| {
                let s = session(f, a[0])?;
                let run = s.optional(c"run")?;
                if !s.truthy()? || !alive(run)? || yes(run, c"writerLeaseToken")? {
                    return flag(f, false);
                }
                let cfg = s.get(c"cfg")?;
                let token = opt(
                    cfg,
                    c"acquireWriter",
                    &[fields(f, &[("sessionId", cfg.get(c"sessionId")?)])?],
                )?;
                if !token.truthy()? {
                    return flag(f, false);
                }
                run.set(c"writerLeaseToken", token)?;
                lifecycle::annotate_live(s, run, token)?;
                flag(f, true)
            }),
        ],
    )?;
    api.set(c"inject", api.get(c"send")?)?;
    Ok(api)
}

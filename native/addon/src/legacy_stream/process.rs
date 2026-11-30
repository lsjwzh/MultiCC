use super::*;

pub(super) fn fingerprint<'a>(s: L<'a>, env: L<'a>) -> Result<L<'a>> {
    if env.nullish()? || !object(env)? {
        return text(s, "");
    }
    let keys = call(s.global()?.get(c"Object")?, c"keys", &[env])?;
    let routes = array(s)?;
    keys.for_each(|key| {
        if call(key, c"startsWith", &[text(s, "ANTHROPIC_")?])?.truthy()? {
            call(routes, c"push", &[key])?;
        }
        Ok(())
    })?;
    call(routes, c"sort", &[])?;
    let pairs = array(s)?;
    routes.for_each(|key| {
        let pair = call(key, c"concat", &[text(s, "=")?, env.get_key(key)?])?;
        call(pairs, c"push", &[pair])?;
        Ok(())
    })?;
    call(pairs, c"join", &[text(s, "\n")?])
}
pub(super) fn kill(proc: L<'_>, sig: &str) -> Result<()> {
    proc.catch(|| call(proc, c"kill", &[text(proc, sig)?]))?;
    Ok(())
}
pub(super) fn escalate(proc: L<'_>) -> Result<()> {
    let timer = timeout(
        proc,
        function(proc, "escalate", 0, 0, |proc, _| {
            kill(proc, "SIGKILL")?;
            undef(proc)
        })?,
        num(proc, 1500.)?,
    )?;
    proc.catch(|| {
        call(
            proc,
            c"once",
            &[
                text(proc, "exit")?,
                function(timer, "clear", 0, 0, |t, _| gl(t, c"clearTimeout", &[t]))?,
            ],
        )
    })?;
    Ok(())
}
pub(super) fn recycle(s: L<'_>) -> Result<()> {
    let proc = s.get(c"proc")?;
    set_bool(s, c"recycling", true)?;
    clear_idle(s)?;
    kill(proc, "SIGTERM")?;
    let ctx = fields(s, &[("s", s), ("proc", proc)])?;
    timeout(
        s,
        function(ctx, "escalateRecycle", 0, 0, |cx, _| {
            let s = cx.get(c"s")?;
            let proc = cx.get(c"proc")?;
            if s.get(c"proc")?.equals(proc)? && prop(s, c"recycling")? {
                kill(proc, "SIGKILL")?;
            }
            undef(s)
        })?,
        num(s, 3000.)?,
    )?;
    Ok(())
}
fn lease(s: L<'_>) -> Result<L<'_>> {
    let f = s.get(c"acquireWriter")?;
    if callable(f)? {
        f.call(s, &[fields(s, &[("sessionId", s.get(c"sessionId")?)])?])
    } else {
        null(s)
    }
}
fn annotate<'a>(s: L<'a>, proc: L<'a>, token: L<'a>, at_spawn: bool) -> Result<()> {
    if token.truthy()? && prop(proc, c"pid")? {
        let ctx = fields(s, &[("s", s), ("proc", proc), ("token", token)])?;
        gl(
            s,
            c"setImmediate",
            &[function(ctx, "annotateWriter", 0, 0, move |ctx, _| {
                let s = ctx.get(c"s")?;
                let proc = if at_spawn {
                    ctx.get(c"proc")?
                } else {
                    s.get(c"proc")?
                };
                quiet(
                    s,
                    c"annotateWriter",
                    &[ctx.get(c"token")?, proc.optional(c"pid")?],
                )?;
                undef(s)
            })?],
        )?;
    }
    Ok(())
}
pub(super) fn acquire<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let s = session(p, a[0])?;
    if !alive(s)? || prop(s.get(c"proc")?, c"writerLeaseToken")? {
        return flag(p, false);
    }
    let token = lease(s)?;
    if !token.truthy()? {
        return flag(p, false);
    }
    let proc = s.get(c"proc")?;
    proc.set(c"writerLeaseToken", token)?;
    annotate(s, proc, token, false)?;
    flag(s, true)
}
pub(super) fn release<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let s = session(p, a[0])?;
    let proc = s.optional(c"proc")?;
    let token = proc.optional(c"writerLeaseToken")?;
    if !token.truthy()? {
        return flag(p, false);
    }
    proc.set(c"writerLeaseToken", null(s)?)?;
    quiet(s, c"releaseWriter", &[token])?;
    flag(s, true)
}
fn active(ctx: L<'_>) -> Result<bool> {
    let s = ctx.get(c"s")?;
    Ok(current(s)? && s.get(c"proc")?.equals(ctx.get(c"proc")?)?)
}
fn listener<'a>(
    ctx: L<'a>,
    emitter: L<'a>,
    event: &'static str,
    n: usize,
    action: Action,
) -> Result<()> {
    let cb = function(ctx, event, n, n, move |ctx, a| {
        if active(ctx)? {
            action(ctx, a)
        } else {
            undef(ctx)
        }
    })?;
    call(emitter, c"on", &[text(ctx, event)?, cb])?;
    Ok(())
}
pub(super) fn spawn(s: L<'_>) -> Result<()> {
    trigger(
        s,
        c"beforeSpawn",
        &[fields(s, &[("sessionId", s.get(c"sessionId")?)])?],
    )?;
    let token = lease(s)?;
    let resume = prop(s, c"started")?;
    let args = array(s)?;
    s.get(c"baseArgs")?.for_each(|v| {
        call(args, c"push", &[v])?;
        Ok(())
    })?;
    call(
        args,
        c"push",
        &[
            text(s, if resume { "--resume" } else { "--session-id" })?,
            s.get(c"sessionId")?,
        ],
    )?;
    let env = s.get(c"env")?;
    let child_env = if env.truthy()? {
        env
    } else {
        let copy = spread(s.get(c"ports")?.get(c"process")?.get(c"env")?)?;
        copy.set(c"TERM", text(s, "dumb")?)?;
        copy.set(c"NO_COLOR", text(s, "1")?)?;
        copy
    };
    let opts = fields(
        s,
        &[
            ("windowsHide", flag(s, true)?),
            ("cwd", s.get(c"cwd")?),
            ("env", child_env),
        ],
    )?;
    opts.spread_from(call(
        s.get(c"ports")?.get(c"writerGroup")?,
        c"detachedSpawn",
        &[],
    )?)?;
    opts.set(
        c"stdio",
        list(s, &[text(s, "pipe")?, text(s, "pipe")?, text(s, "pipe")?])?,
    )?;
    let proc = match port(s, c"spawn", &[s.get(c"cmd")?, args, opts]) {
        Ok(proc) => proc,
        Err(e) => {
            let value = s.exception_value()?;
            if token.truthy()? {
                quiet(s, c"releaseWriter", &[token])?;
            }
            return Err(match value {
                Some(v) => v.throw_error(),
                None => e,
            });
        }
    };
    s.set(c"proc", proc)?;
    proc.set(c"writerLeaseToken", fallback(token, V::Null)?)?;
    annotate(s, proc, token, true)?;
    let ctx = fields(s, &[("s", s), ("proc", proc)])?;
    call(
        proc,
        c"once",
        &[
            text(s, "close")?,
            function(ctx, "releaseGroup", 0, 0, |ctx, _| {
                let s = ctx.get(c"s")?;
                let proc = ctx.get(c"proc")?;
                let token = proc.get(c"writerLeaseToken")?;
                proc.set(c"writerLeaseToken", null(s)?)?;
                if token.truthy()? {
                    let lease = fields(s, &[("s", s), ("token", token)])?;
                    let cb = function(lease, "release", 0, 0, |cx, _| {
                        quiet(cx.get(c"s")?, c"releaseWriter", &[cx.get(c"token")?])?;
                        undef(cx)
                    })?;
                    call(
                        s.get(c"ports")?.get(c"writerGroup")?,
                        c"whenGroupEmpty",
                        &[proc.get(c"pid")?, cb],
                    )?;
                }
                undef(s)
            })?,
        ],
    )?;
    set_bool(s, c"lastSpawnWasResume", resume)?;
    s.set(c"spawnedFingerprint", fingerprint(s, env)?)?;
    s.set(c"spawnedVault", port(s, c"envDigest", &[env])?)?;
    let contract = s.get(c"spawnContract")?;
    s.set(
        c"spawnedContract",
        if contract.nullish()? {
            null(s)?
        } else {
            contract
        },
    )?;
    s.set(c"lineBuf", text(s, "")?)?;
    s.set(c"stderrTail", text(s, "")?)?;
    listener(ctx, proc.get(c"stdout")?, "data", 1, |ctx, a| {
        events::stdout(ctx.get(c"s")?, a[0])?;
        undef(ctx)
    })?;
    listener(ctx, proc.get(c"stderr")?, "data", 1, |ctx, a| {
        let s = ctx.get(c"s")?;
        let tail = call(
            s.get(c"stderrTail")?,
            c"concat",
            &[call(a[0], c"toString", &[])?],
        )?;
        s.set(c"stderrTail", call(tail, c"slice", &[num(s, -1000.)?])?)?;
        undef(s)
    })?;
    listener(ctx, proc.get(c"stdin")?, "error", 0, |ctx, _| {
        let s = ctx.get(c"s")?;
        set_bool(s, c"recycling", true)?;
        let proc = ctx.get(c"proc")?;
        kill(proc, "SIGTERM")?;
        escalate(proc)?;
        undef(s)
    })?;
    listener(ctx, proc, "exit", 2, |ctx, a| {
        events::exit(ctx.get(c"s")?, a[0], a[1], undef(ctx)?)?;
        undef(ctx)
    })?;
    listener(ctx, proc, "error", 1, |ctx, a| {
        let s = ctx.get(c"s")?;
        if prop(ctx.get(c"proc")?, c"pid")? {
            set_bool(s, c"recycling", true)?;
        } else {
            events::exit(s, null(s)?, null(s)?, a[0])?;
        }
        undef(s)
    })?;
    let monitor = if prop(s, c"monitorAdmission")? && prop(s, c"onBackgroundEvent")? {
        port(
            s,
            c"createMonitorControl",
            &[
                proc,
                function(s, "background", 1, 1, |s, a| {
                    call(s, c"onBackgroundEvent", a)
                })?,
                function(s, "matchesPrompt", 1, 1, |s, a| {
                    flag(s, s.get(c"current")?.optional(c"text")?.equals(a[0])?)
                })?,
            ],
        )?
    } else {
        null(s)?
    };
    s.set(c"monitorControl", monitor)?;
    if monitor.truthy()? {
        call(
            monitor.get(c"initialized")?,
            c"then",
            &[
                function(ctx, "initialized", 0, 0, |ctx, _| {
                    if active(ctx)? {
                        dispatch::pump(ctx.get(c"s")?)?;
                    }
                    undef(ctx)
                })?,
                function(ctx, "initFailed", 1, 1, |ctx, a| {
                    let s = ctx.get(c"s")?;
                    if active(ctx)? {
                        call(s.get(c"queue")?, c"splice", &[num(s, 0.)?])?.for_each(|q| {
                            call(q, c"reject", &[a[0]])?;
                            Ok(())
                        })?;
                        cancel(s)?;
                    }
                    undef(s)
                })?,
            ],
        )?;
    }
    Ok(())
}

//! Resident Codex/ZCode/AGY bridge state. Child handles are IO ports; lifecycle and dispatch are Rust.
mod process;
mod protocol;
use crate::host_api::*;
use napi_derive::napi;
use std::ffi::CStr;
fn prop(s: L<'_>, k: &CStr) -> Result<bool> {
    s.optional(k)?.truthy()
}
fn set(s: L<'_>, k: &CStr, v: bool) -> Result<()> {
    s.set(k, flag(s, v)?)
}
fn session<'a>(p: L<'a>, name: L<'a>) -> Result<L<'a>> {
    call(p.get(c"sessions")?, c"get", &[name])
}
fn current(s: L<'_>) -> Result<bool> {
    session(s.get(c"ports")?, s.get(c"name")?)?.equals(s)
}
fn alive(s: L<'_>) -> Result<bool> {
    let proc = s.optional(c"proc")?;
    Ok(proc.truthy()? && proc.get(c"exitCode")?.equals(null(s)?)? && !prop(proc, c"killed")?)
}
fn trigger<'a>(s: L<'a>, k: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    if callable(s.optional(k)?)? {
        call(s, k, args)
    } else {
        undef(s)
    }
}
fn safe<'a>(s: L<'a>, k: &CStr, args: &[L<'a>]) -> Result<()> {
    s.catch(|| trigger(s, k, args))?;
    Ok(())
}
fn port<'a>(s: L<'a>, k: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    call(s.get(c"ports")?, k, args)
}
fn list<'a>(s: L<'a>, values: &[L<'a>]) -> Result<L<'a>> {
    let v = array(s)?;
    call(v, c"push", values)?;
    Ok(v)
}
fn timer<'a>(s: L<'a>, cb: L<'a>, ms: L<'a>) -> Result<L<'a>> {
    let t = call(s.global()?, c"setTimeout", &[cb, ms])?;
    if callable(t.get(c"unref")?)? {
        call(t, c"unref", &[])?;
    }
    Ok(t)
}
fn clear_idle(s: L<'_>) -> Result<()> {
    if s.truthy()? && prop(s, c"idleTimer")? {
        call(s.global()?, c"clearTimeout", &[s.get(c"idleTimer")?])?;
        s.set(c"idleTimer", null(s)?)?;
    }
    Ok(())
}
fn queued(s: L<'_>) -> Result<bool> {
    s.get(c"queue")?.get(c"length")?.truthy()
}
fn bg(s: L<'_>) -> Result<bool> {
    Ok(s.get(c"backgroundActive")?.number()? > 0.)
}
fn arm_idle(s: L<'_>) -> Result<()> {
    clear_idle(s)?;
    let callback = function(s, "reclaimIdle", 0, 0, |s, _| {
        if current(s)? && alive(s)? && !prop(s, c"busy")? && !queued(s)? && !bg(s)? {
            set(s, c"recycling", true)?;
            let proc = s.get(c"proc")?;
            s.catch(|| call(proc.get(c"stdin")?, c"end", &[]))?;
            process::escalate(proc, 1500.)?;
        }
        undef(s)
    })?;
    s.set(
        c"idleTimer",
        timer(
            s,
            callback,
            fallback(s.get(c"idleMs")?, V::Number(600000.))?,
        )?,
    )
}
fn recycle_child(s: L<'_>) -> Result<()> {
    let proc = s.get(c"proc")?;
    set(s, c"recycling", true)?;
    clear_idle(s)?;
    s.catch(|| call(proc, c"kill", &[text(s, "SIGTERM")?]))?;
    let f = fields(s, &[("state", s), ("proc", proc)])?;
    timer(
        s,
        function(f, "killRecycled", 0, 0, |f, _| {
            let s = f.get(c"state")?;
            if s.get(c"proc")?.equals(f.get(c"proc")?)? && prop(s, c"recycling")? {
                s.catch(|| call(f.get(c"proc")?, c"kill", &[text(s, "SIGKILL")?]))?;
            }
            undef(s)
        })?,
        num(s, 3000.)?,
    )?;
    Ok(())
}
fn pump(s: L<'_>) -> Result<()> {
    if !current(s)? || prop(s, c"busy")? || prop(s, c"recycling")? {
        return Ok(());
    }
    let closer = s.get(c"ports")?.get(c"closer")?;
    let name = s.get(c"name")?;
    if call(closer, c"isClosing", &[name])?.truthy()? {
        if !prop(s, c"joiningClose")? {
            set(s, c"joiningClose", true)?;
            then(call(closer, c"drained", &[name])?, s, |s, _| {
                set(s, c"joiningClose", false)?;
                pump(s)?;
                undef(s)
            })?;
        }
        return Ok(());
    }
    if protocol::extra(s, c"exitEvent")?.is_string("close")? && prop(s, c"proc")? && !alive(s)? {
        return Ok(());
    }
    let next = call(s.get(c"queue")?, c"shift", &[])?;
    if !next.truthy()? {
        return Ok(());
    }
    if alive(s)?
        && !s.get(c"spawnedVault")?.nullish()?
        && !port(s, c"envDigest", &[s.get(c"env")?])?.equals(s.get(c"spawnedVault")?)?
    {
        set(s, c"recycleRequested", true)?;
    }
    if alive(s)?
        && !s.get(c"spawnedFingerprint")?.equals(null(s)?)?
        && !protocol::fingerprint(s)?.equals(s.get(c"spawnedFingerprint")?)?
    {
        if bg(s)? {
            let e = error_value(s, "Background work still owns the process")?;
            e.set(c"code", text(s, "CHAT_BACKGROUND_ACTIVE")?)?;
            call(next, c"reject", &[e])?;
            return Ok(());
        }
        call(s.get(c"queue")?, c"unshift", &[next])?;
        set(s, c"recycleRequested", false)?;
        return recycle_child(s);
    }
    if alive(s)? && prop(s, c"recycleRequested")? && !bg(s)? {
        call(s.get(c"queue")?, c"unshift", &[next])?;
        set(s, c"recycleRequested", false)?;
        return recycle_child(s);
    }
    if !alive(s)? {
        if let Err(e) = process::spawn(s) {
            let e = s.exception_value()?.unwrap_or(error_value(s, &e.reason)?);
            call(next, c"reject", &[e])?;
            return Ok(());
        }
    }
    set(s, c"busy", true)?;
    s.set(c"current", next)?;
    clear_idle(s)?;
    safe(next, c"onTiming", &[text(s, "spawned")?])?;
    let write: Result<()> = (|| {
        let turn = next.get(c"turn")?;
        let request = fields(s, &[("text", next.get(c"text")?)])?;
        for key in [c"model", c"effort"] {
            let v = turn.optional(key)?;
            if v.truthy()? {
                request.set(key, v)?;
            }
        }
        let line = text(
            s,
            &format!("{}\n", fold_string(json_call(s, c"stringify", request)?)?),
        )?;
        call(s.get(c"proc")?.get(c"stdin")?, c"write", &[line])?;
        safe(next, c"onTiming", &[text(s, "sent")?])?;
        Ok(())
    })();
    if let Err(e) = write {
        let e = s.exception_value()?.unwrap_or(error_value(s, &e.reason)?);
        set(s, c"busy", false)?;
        s.set(c"current", null(s)?)?;
        call(next, c"reject", &[e])?;
    }
    Ok(())
}
const CALLBACKS: &[&CStr] = &[
    c"onExit",
    c"onSpawn",
    c"onDispose",
    c"beforeSpawn",
    c"acquireWriter",
    c"releaseWriter",
    c"annotateWriter",
    c"onBackgroundEvent",
];
fn ensure<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let name = a[0];
    let cfg = a[1];
    let s = session(p, name)?;
    let protocol = protocol::name(cfg.get(c"streamBackend")?)?;
    if !s.truthy()? {
        let s = fields(
            p,
            &[
                ("ports", p),
                ("name", name),
                ("cmd", cfg.get(c"cmd")?),
                ("cwd", cfg.get(c"cwd")?),
                ("launchKey", cfg.get(c"launchKey")?),
                ("threadId", fallback(cfg.get(c"sessionId")?, V::Null)?),
                ("protocol", text(p, protocol)?),
                (
                    "baseArgs",
                    if cfg.get(c"baseArgs")?.truthy()? {
                        cfg.get(c"baseArgs")?
                    } else {
                        array(p)?
                    },
                ),
                (
                    "env",
                    if cfg.get(c"env")?.truthy()? {
                        cfg.get(c"env")?
                    } else {
                        fields(p, &[])?
                    },
                ),
                ("idleMs", fallback(cfg.get(c"idleMs")?, V::Number(600000.))?),
                ("queue", array(p)?),
                ("started", flag(p, cfg.get(c"sessionId")?.truthy()?)?),
            ],
        )?;
        for key in CALLBACKS {
            s.set(key, fallback(cfg.get(key)?, V::Null)?)?;
        }
        for key in [
            c"proc",
            c"current",
            c"idleTimer",
            c"spawnedFingerprint",
            c"spawnedVault",
        ] {
            s.set(key, null(p)?)?;
        }
        for key in [c"busy", c"recycling", c"recycleRequested"] {
            set(s, key, false)?;
        }
        for key in [c"backgroundActive", c"jsonlParseErrors"] {
            s.set(key, num(p, 0.)?)?;
        }
        for key in [c"lineBuf", c"stderrTail"] {
            s.set(key, text(p, "")?)?;
        }
        call(p.get(c"sessions")?, c"set", &[name, s])?;
        return Ok(s);
    }
    let different = !s.get(c"protocol")?.is_string(protocol)?;
    let configure = if protocol == "agy" {
        p.get(c"agy")?.get(c"configure")?
    } else {
        undef(p)?
    };
    if different || configure.truthy()? {
        for key in [c"cmd", c"cwd"] {
            if !cfg.get(key)?.undefined()? {
                s.set(key, cfg.get(key)?)?;
            }
        }
    }
    if different {
        s.set(c"protocol", text(p, protocol)?)?;
        s.set(c"threadId", null(p)?)?;
        set(s, c"recycleRequested", alive(s)?)?;
    }
    if callable(configure)? {
        configure.call(p.get(c"agy")?, &[s, cfg, flag(p, alive(s)?)?])?;
    }
    for key in [c"baseArgs", c"env"] {
        if !cfg.get(key)?.undefined()? {
            s.set(key, cfg.get(key)?)?;
        }
    }
    s.set(c"onSpawn", cfg.get(c"onSpawn")?)?;
    for key in CALLBACKS {
        if *key != c"onSpawn" && !cfg.get(key)?.undefined()? {
            s.set(key, cfg.get(key)?)?;
        }
    }
    if protocol == "codex" && cfg.get(c"sessionId")?.equals(null(p)?)? && prop(s, c"threadId")? {
        s.set(c"threadId", null(p)?)?;
        set(s, c"recycleRequested", alive(s)?)?;
    }
    if cfg.get(c"sessionId")?.truthy()? {
        s.set(c"threadId", cfg.get(c"sessionId")?)?;
    }
    Ok(s)
}
fn send<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let s = session(p, a[0])?;
    if !s.truthy()? {
        let e = error_value(
            p,
            &format!(
                "codex app-server session \"{}\" not ensured",
                fold_string(a[0])?
            ),
        )?;
        return call(p.global()?.get(c"Promise")?, c"reject", &[e]);
    }
    let opts = default_object(a[3])?;
    let item = fields(
        p,
        &[
            ("state", s),
            ("text", a[1]),
            ("onEvent", a[2]),
            ("turn", fallback(opts.get(c"turnOptions")?, V::Null)?),
            ("onTiming", fallback(opts.get(c"onTiming")?, V::Null)?),
            ("eventCount", num(p, 0.)?),
            ("firstByteReported", flag(p, false)?),
        ],
    )?;
    p.global()?
        .get(c"Promise")?
        .construct(&[function(item, "enqueue", 2, 2, |item, a| {
            item.set(c"resolve", a[0])?;
            item.set(c"reject", a[1])?;
            let s = item.get(c"state")?;
            call(s.get(c"queue")?, c"push", &[item])?;
            pump(s)?;
            undef(s)
        })?])
}
fn cancel(s: L<'_>, closing: bool) -> Result<()> {
    if !s.truthy()? {
        return Ok(());
    }
    if !protocol::extra(s, c"cancelCurrentOnly")?.truthy()? || closing {
        call(s.get(c"queue")?, c"splice", &[num(s, 0.)?])?
            .for_each(|q| safe(q, c"reject", &[error_value(s, "cancelled")?]))?;
    }
    if prop(s, c"proc")? {
        set(s, c"recycling", true)?;
        let proc = s.get(c"proc")?;
        s.catch(|| call(proc, c"kill", &[text(s, "SIGTERM")?]))?;
        process::escalate(proc, 1500.)?;
    }
    Ok(())
}
fn close<'a>(p: L<'a>, name: L<'a>) -> Result<L<'a>> {
    let s = session(p, name)?;
    call(p.get(c"closer")?, c"track", &[name, s.optional(c"proc")?])?;
    cancel(s, true)?;
    if !s.truthy()? {
        return undef(p);
    }
    clear_idle(s)?;
    let cur = s.get(c"current")?;
    s.set(c"current", null(p)?)?;
    set(s, c"busy", false)?;
    s.set(c"proc", null(p)?)?;
    if cur.truthy()? {
        safe(
            cur,
            c"reject",
            &[error_value(s, "codex app-server session closed")?],
        )?;
    }
    if bg(s)? || s.optional(c"nativeTaskIds")?.optional(c"size")?.number()? > 0. {
        s.set(c"backgroundActive", num(p, 0.)?)?;
        trigger(s.optional(c"nativeTaskIds")?, c"clear", &[])?;
        safe(
            s,
            c"onExit",
            &[fields(
                s,
                &[
                    ("code", null(p)?),
                    ("signal", text(s, "SIGTERM")?),
                    ("wasBusy", flag(p, false)?),
                ],
            )?],
        )?;
    }
    safe(s, c"onDispose", &[])?;
    call(p.get(c"sessions")?, c"delete", &[name])?;
    call(p, c"releaseResidentRoute", &[name])?;
    undef(p)
}
fn status<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let s = session(p, a[0])?;
    if !s.truthy()? {
        return null(p);
    }
    fields(
        p,
        &[
            ("alive", flag(p, alive(s)?)?),
            ("busy", s.get(c"busy")?),
            ("queued", s.get(c"queue")?.get(c"length")?),
            ("started", s.get(c"started")?),
            (
                "pid",
                if prop(s, c"proc")? {
                    s.get(c"proc")?.get(c"pid")?
                } else {
                    null(p)?
                },
            ),
            ("threadId", s.get(c"threadId")?),
            ("recycling", s.get(c"recycling")?),
            ("recycleRequested", s.get(c"recycleRequested")?),
            ("backend", s.get(c"protocol")?),
            ("backgroundActive", flag(p, bg(s)?)?),
        ],
    )
}
fn recycle<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let s = session(p, a[0])?;
    let known = s.truthy()?;
    let applied = if !known {
        "unknown-session"
    } else {
        s.set(c"recycleReason", fallback(a[1], "recycle".into())?)?;
        if !alive(s)? {
            "not-running"
        } else if prop(s, c"busy")? || queued(s)? || prop(s, c"recycling")? {
            set(s, c"recycleRequested", true)?;
            "deferred-boundary"
        } else if bg(s)? {
            set(s, c"recycleRequested", true)?;
            "deferred-background"
        } else {
            set(s, c"recycleRequested", false)?;
            recycle_child(s)?;
            "now"
        }
    };
    fields(
        p,
        &[("ok", flag(p, known)?), ("applied", text(p, applied)?)],
    )
}
fn create<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let api = defaulted_methods(
        p,
        &[
            ("ensure", 2, 2, ensure),
            ("send", 3, 4, send),
            ("inject", 3, 4, |p, a| {
                a[1] = string(a[1])?;
                send(p, a)
            }),
            ("cancel", 1, 2, |p, a| {
                cancel(session(p, a[0])?, a[1].truthy()?)?;
                undef(p)
            }),
            ("close", 1, 1, |p, a| close(p, a[0])),
            ("closeAndWait", 2, 2, |p, a| {
                let f = fields(p, &[("ports", p), ("name", a[0])])?;
                call(
                    p.get(c"closer")?,
                    c"wait",
                    &[
                        a[0],
                        function(f, "close", 0, 0, |f, _| {
                            close(f.get(c"ports")?, f.get(c"name")?)
                        })?,
                        a[1],
                    ],
                )
            }),
            ("waitForClose", 2, 2, |p, a| {
                call(
                    p.get(c"closer")?,
                    c"wait",
                    &[a[0], function(p, "noop", 0, 0, |p, _| undef(p))?, a[1]],
                )
            }),
            ("isAlive", 1, 1, |p, a| flag(p, alive(session(p, a[0])?)?)),
            ("status", 1, 1, status),
            ("recycle", 2, 2, recycle),
            ("releaseWriterLease", 1, 1, |p, a| {
                let s = session(p, a[0])?;
                let proc = s.optional(c"proc")?;
                let token = proc.optional(c"writerLeaseToken")?;
                if !proc.truthy()? || !token.truthy()? {
                    return flag(p, false);
                }
                proc.set(c"writerLeaseToken", null(p)?)?;
                safe(s, c"releaseWriter", &[token])?;
                flag(p, true)
            }),
            ("acquireWriterLease", 1, 1, |p, a| {
                let s = session(p, a[0])?;
                if !s.truthy()?
                    || !alive(s)?
                    || s.get(c"proc")?.get(c"writerLeaseToken")?.truthy()?
                {
                    return flag(p, false);
                }
                let token = trigger(
                    s,
                    c"acquireWriter",
                    &[fields(p, &[("sessionId", s.get(c"threadId")?)])?],
                )?;
                if !token.truthy()? {
                    return flag(p, false);
                }
                let proc = s.get(c"proc")?;
                proc.set(c"writerLeaseToken", token)?;
                process::annotate(s, proc, token)?;
                flag(p, true)
            }),
        ],
    )?;
    api.set(c"isClosing", p.get(c"closer")?.get(c"isClosing")?)?;
    Ok(api)
}
#[napi]
pub fn codex_app_stream_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    p.set(c"sessions", p.global()?.get(c"Map")?.construct(&[])?)?;
    Ok(methods(p, &[("createCodexAppStream", 0, create)])?.raw())
}

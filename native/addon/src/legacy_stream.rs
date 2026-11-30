//! Persistent JSON-lines child lane. A session owns one child and serializes turns.
mod dispatch;
mod events;
mod process;
use crate::host_api::*;
use napi_derive::napi;
use std::ffi::CStr;

const IDLE: f64 = 600_000.;
fn prop(s: L<'_>, k: &CStr) -> Result<bool> {
    s.get(k)?.truthy()
}
fn session<'a>(p: L<'a>, name: L<'a>) -> Result<L<'a>> {
    call(p.get(c"sessions")?, c"get", &[name])
}
fn current(s: L<'_>) -> Result<bool> {
    session(s.get(c"ports")?, s.get(c"name")?)?.equals(s)
}
fn trigger<'a>(s: L<'a>, key: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    let cb = s.get(key)?;
    if callable(cb)? {
        cb.call(s, args)
    } else {
        undef(s)
    }
}
fn quiet<'a>(s: L<'a>, key: &CStr, args: &[L<'a>]) -> Result<()> {
    s.catch(|| trigger(s, key, args))?;
    Ok(())
}
fn port<'a>(s: L<'a>, key: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    s.get(c"ports")?.get(key)?.call_plain(args)
}
fn gl<'a>(s: L<'a>, k: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    call(s.global()?, k, args)
}
fn alive(s: L<'_>) -> Result<bool> {
    let proc = s.optional(c"proc")?;
    Ok(proc.truthy()? && proc.get(c"exitCode")?.equals(null(s)?)? && !prop(proc, c"killed")?)
}
fn list<'a>(s: L<'a>, values: &[L<'a>]) -> Result<L<'a>> {
    let a = array(s)?;
    call(a, c"push", values)?;
    Ok(a)
}
fn bg(s: L<'_>) -> Result<bool> {
    trigger(s, c"isBackgroundActive", &[])?.truthy()
}
fn has_queue(s: L<'_>) -> Result<bool> {
    prop(s.get(c"queue")?, c"length")
}
fn set_bool(s: L<'_>, k: &CStr, v: bool) -> Result<()> {
    s.set(k, flag(s, v)?)
}
fn clear_idle(s: L<'_>) -> Result<()> {
    let timer = s.get(c"idleTimer")?;
    if timer.truthy()? {
        gl(s, c"clearTimeout", &[timer])?;
        s.set(c"idleTimer", null(s)?)?;
    }
    Ok(())
}
fn timeout<'a>(s: L<'a>, cb: L<'a>, ms: L<'a>) -> Result<L<'a>> {
    let t = gl(s, c"setTimeout", &[cb, ms])?;
    if callable(t.get(c"unref")?)? {
        call(t, c"unref", &[])?;
    }
    Ok(t)
}
fn later_pump(s: L<'_>) -> Result<()> {
    gl(
        s,
        c"setImmediate",
        &[function(s, "pump", 0, 0, |s, _| {
            if current(s)? {
                dispatch::pump(s)?;
            }
            undef(s)
        })?],
    )?;
    Ok(())
}
fn arm_idle(s: L<'_>) -> Result<()> {
    clear_idle(s)?;
    let cb = function(s, "reclaimIdle", 0, 0, |s, _| {
        if !current(s)? || !alive(s)? || prop(s, c"busy")? || has_queue(s)? {
            return undef(s);
        }
        if bg(s)? {
            arm_idle(s)?;
        } else {
            set_bool(s, c"recycling", true)?;
            let proc = s.get(c"proc")?;
            s.catch(|| call(proc.get(c"stdin")?, c"end", &[]))?;
            process::escalate(proc)?;
        }
        undef(s)
    })?;
    s.set(
        c"idleTimer",
        timeout(s, cb, fallback(s.get(c"idleMs")?, V::Number(IDLE))?)?,
    )
}
const OVERRIDES: &[&CStr] = &[
    c"baseArgs",
    c"beforeSpawn",
    c"acquireWriter",
    c"releaseWriter",
    c"annotateWriter",
    c"env",
    c"onNewSessionId",
    c"onResumeTargetMissing",
    c"onBackgroundEvent",
    c"onExit",
    c"onDispose",
    c"isBackgroundActive",
    c"backgroundHold",
    c"spawnContract",
];
fn ensure<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let name = a[0];
    let cfg = a[1];
    let prev = session(p, name)?;
    if prev.truthy()? {
        for &k in OVERRIDES {
            let v = cfg.get(k)?;
            if !v.undefined()? {
                prev.set(k, v)?;
            }
        }
        return Ok(prev);
    }
    let s = fields(
        p,
        &[
            ("ports", p),
            ("name", name),
            ("cmd", cfg.get(c"cmd")?),
            ("cwd", cfg.get(c"cwd")?),
            ("sessionId", cfg.get(c"sessionId")?),
            ("queue", array(p)?),
            ("idleMs", fallback(cfg.get(c"idleMs")?, V::Number(IDLE))?),
        ],
    )?;
    for &k in OVERRIDES {
        let v = cfg.get(k)?;
        let v = match k {
            k if k == c"baseArgs" => {
                if v.truthy()? {
                    v
                } else {
                    array(p)?
                }
            }
            k if k == c"env" => {
                if v.truthy()? {
                    v
                } else {
                    fields(p, &[])?
                }
            }
            k if k == c"spawnContract" => {
                if v.nullish()? {
                    null(p)?
                } else {
                    v
                }
            }
            _ => fallback(v, V::Null)?,
        };
        s.set(k, v)?;
    }
    for k in [
        c"proc",
        c"current",
        c"idleTimer",
        c"spawnedFingerprint",
        c"spawnedVault",
    ] {
        s.set(k, null(s)?)?;
    }
    for k in [
        c"busy",
        c"recycling",
        c"recycleRequested",
        c"lastSpawnWasResume",
    ] {
        set_bool(s, k, false)?;
    }
    for k in [c"lineBuf", c"stderrTail", c"recycleReason"] {
        s.set(k, text(s, "")?)?;
    }
    set_bool(s, c"started", cfg.get(c"resume")?.is_true()?)?;
    set_bool(
        s,
        c"monitorAdmission",
        cfg.get(c"monitorAdmission")?.is_true()?,
    )?;
    call(p.get(c"sessions")?, c"set", &[name, s])?;
    Ok(s)
}
fn status<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let s = session(p, a[0])?;
    if !s.truthy()? {
        return null(p);
    }
    let proc = s.get(c"proc")?;
    fields(
        s,
        &[
            ("alive", flag(s, alive(s)?)?),
            ("busy", s.get(c"busy")?),
            ("queued", s.get(c"queue")?.get(c"length")?),
            ("backgroundActive", flag(s, bg(s)?)?),
            ("started", s.get(c"started")?),
            (
                "pid",
                if proc.truthy()? {
                    proc.get(c"pid")?
                } else {
                    null(s)?
                },
            ),
            ("recycling", s.get(c"recycling")?),
            ("recycleRequested", s.get(c"recycleRequested")?),
        ],
    )
}
fn recycle<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let s = session(p, a[0])?;
    let known = s.truthy()?;
    let result = if !known {
        "unknown-session"
    } else {
        s.set(c"recycleReason", fallback(a[1], V::from("recycle"))?)?;
        if !alive(s)? {
            "not-running"
        } else if prop(s, c"busy")? || has_queue(s)? || prop(s, c"recycling")? {
            set_bool(s, c"recycleRequested", true)?;
            "deferred-boundary"
        } else if bg(s)? {
            set_bool(s, c"recycleRequested", true)?;
            "deferred-background"
        } else {
            set_bool(s, c"recycleRequested", false)?;
            process::recycle(s)?;
            "now"
        }
    };
    fields(p, &[("ok", flag(p, known)?), ("applied", text(p, result)?)])
}
fn cancel(s: L<'_>) -> Result<()> {
    if !s.truthy()? {
        return Ok(());
    }
    let pending = call(s.get(c"queue")?, c"splice", &[num(s, 0.)?])?;
    pending.for_each(|q| quiet(q, c"reject", &[error_value(q, "cancelled")?]))?;
    let hold = s.get(c"current")?.optional(c"hold")?;
    if hold.optional(c"held")?.truthy()? {
        call(hold, c"flush", &[])?;
    }
    let proc = s.get(c"proc")?;
    if proc.truthy()? {
        set_bool(s, c"recycling", true)?;
        process::kill(proc, "SIGTERM")?;
        process::escalate(proc)?;
    }
    Ok(())
}
fn close<'a>(p: L<'a>, name: L<'a>) -> Result<L<'a>> {
    let s = session(p, name)?;
    call(p.get(c"closer")?, c"track", &[name, s.optional(c"proc")?])?;
    cancel(s)?;
    if s.truthy()? {
        clear_idle(s)?;
        let cur = s.get(c"current")?;
        s.set(c"current", null(s)?)?;
        set_bool(s, c"busy", false)?;
        s.set(c"proc", null(s)?)?;
        if cur.truthy()? {
            quiet(cur, c"reject", &[error_value(s, "stream session closed")?])?;
        }
        quiet(s, c"onDispose", &[])?;
        call(p.get(c"sessions")?, c"delete", &[name])?;
    }
    undef(p)
}
fn held<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let s = session(p, a[0])?;
    if !s.truthy()? {
        return null(p);
    }
    let contract = s.get(c"spawnedContract")?;
    fields(
        s,
        &[
            (
                "held",
                flag(
                    s,
                    s.get(c"current")?
                        .optional(c"hold")?
                        .optional(c"held")?
                        .truthy()?,
                )?,
            ),
            ("alive", flag(s, alive(s)?)?),
            ("attributable", flag(s, false)?),
            (
                "contract",
                if contract.nullish()? {
                    null(s)?
                } else {
                    contract
                },
            ),
        ],
    )
}
#[napi]
pub fn legacy_stream_owner(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    p.set(c"sessions", p.global()?.get(c"Map")?.construct(&[])?)?;
    let api = defaulted_methods(
        p,
        &[
            ("ensure", 2, 2, ensure),
            ("send", 3, 4, dispatch::send),
            ("inject", 3, 4, |p, a| {
                a[1] = string(a[1])?;
                dispatch::send(p, a)
            }),
            ("cancel", 1, 1, |p, a| {
                cancel(session(p, a[0])?)?;
                undef(p)
            }),
            ("close", 1, 1, |p, a| close(p, a[0])),
            ("closeAndWait", 2, 2, |p, a| {
                let ctx = fields(p, &[("ports", p), ("name", a[0])])?;
                call(
                    p.get(c"closer")?,
                    c"wait",
                    &[
                        a[0],
                        function(ctx, "close", 0, 0, |ctx, _| {
                            close(ctx.get(c"ports")?, ctx.get(c"name")?)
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
            ("heldTurn", 1, 1, held),
            ("acquireWriterLease", 1, 1, process::acquire),
            ("releaseWriterLease", 1, 1, process::release),
        ],
    )?;
    api.set(c"isClosing", p.get(c"closer")?.get(c"isClosing")?)?;
    Ok(api.raw())
}

//! Restart HTTP lifecycle owner. Only process launch and event-loop scheduling
//! remain injected Node ports; no request policy is delegated to JavaScript.
use crate::event_push_ports::util::*;
use napi_derive::napi;
use std::ffi::CStr;

fn dep<'a>(p: L<'a>, key: &CStr) -> Result<L<'a>> {
    p.get(c"deps")?.get(key)
}
fn run<'a>(p: L<'a>, key: &CStr) -> Result<L<'a>> {
    dep(p, key)?.call_plain(&[])
}
fn state(p: L<'_>) -> Result<L<'_>> {
    p.get(c"state")
}
fn reply<'a>(p: L<'a>, status: i32, body: L<'a>) -> Result<L<'a>> {
    send(p.get(c"res")?, Some(status), body)
}
fn bad<'a>(p: L<'a>, status: i32, message: &str, code: Option<&str>) -> Result<L<'a>> {
    let body = fields(p, &[("error", text(p, message)?)])?;
    if let Some(code) = code {
        body.set(c"code", text(p, code)?)?;
    }
    reply(p, status, body)
}
fn failure<'a>(p: L<'a>, error: L<'a>, synchronous: bool) -> Result<L<'a>> {
    let st = state(p)?;
    if st.get(c"at")?.equals(p.get(c"scheduledAt")?)? {
        st.set(c"scheduled", flag(p, false)?)?;
        st.set(c"at", num(p, 0.0)?)?;
    }
    call(
        dep(p, c"log")?,
        c"error",
        &[
            text(p, "[multicc] /api/restart: could not schedule restart")?,
            if error.truthy()? {
                error.get(c"message")?
            } else {
                error
            },
        ],
    )?;
    let code = if synchronous
        && error.truthy()?
        && matches(or(error.get(c"code")?, text(p, "")?)?, "^RESTART_[A-Z_]+$")?
    {
        error.get(c"code")?
    } else {
        text(p, "RESTART_SCHEDULE_FAILED")?
    };
    reply(
        p,
        503,
        fields(
            p,
            &[
                ("error", text(p, "restart could not be scheduled")?),
                ("code", code),
                ("requestId", p.get(c"req")?.get(c"id")?),
            ],
        )?,
    )
}
fn exit<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    if let Err(error) = dep(p, c"desktopExit")?.call_plain(&[p.get(c"reason")?]) {
        let error = caught_value(p, error)?;
        call(
            dep(p, c"log")?,
            c"error",
            &[
                p.get(c"exitError")?,
                if error.truthy()? {
                    error.get(c"message")?
                } else {
                    error
                },
            ],
        )?;
    }
    undef(p)
}
fn schedule_exit(p: L<'_>, desktop: bool) -> Result<()> {
    let p = copy(
        p,
        &[
            (
                "reason",
                text(
                    p,
                    if desktop {
                        "desktop-shutdown"
                    } else {
                        "restart"
                    },
                )?,
            ),
            (
                "exitError",
                text(
                    p,
                    if desktop {
                        "[multicc] /api/desktop-shutdown: shutdown failed"
                    } else {
                        "[multicc] /api/restart: shutdown failed"
                    },
                )?,
            ),
        ],
    )?;
    let callback = function(p, "shutdown", 0, 0, exit)?;
    if desktop {
        root(p)?.get(c"setImmediate")?.call_plain(&[callback])?;
    } else {
        root(p)?
            .get(c"setTimeout")?
            .call_plain(&[callback, num(p, 250.0)?])?;
    }
    Ok(())
}
fn success<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    // Destructure before replying, matching the original Promise continuation.
    let mode = a[0].get(c"mode")?;
    let generation = a[0].get(c"generation")?;
    let supervisor = a[0].get(c"supervisorPid")?;
    reply(
        p,
        202,
        fields(
            p,
            &[
                ("ok", flag(p, true)?),
                ("status", text(p, "scheduled")?),
                ("activeStreaming", p.get(c"activeStreaming")?),
                ("mode", mode),
                ("restartId", generation),
                ("supervisorPid", supervisor),
            ],
        )?,
    )?;
    schedule_exit(p, false)?;
    undef(p)
}
fn restart(p: L<'_>) -> Result<L<'_>> {
    let st = state(p)?;
    if st.get(c"scheduled")?.truthy()?
        && date_now(p)?.number()? - st.get(c"at")?.number()? > 90000.0
    {
        let seconds = call(
            p.global()?.get(c"Math")?,
            c"round",
            &[num(
                p,
                (date_now(p)?.number()? - st.get(c"at")?.number()?) / 1000.0,
            )?],
        )?;
        call(dep(p, c"log")?, c"log", &[cat(p, &[
            text(p, "[multicc] /api/restart: previous restart did not replace this process after ")?, seconds,
            text(p, "s — resetting flag to allow retry")?])?])?;
        st.set(c"scheduled", flag(p, false)?)?;
    }
    if run(p, c"getShuttingDown")?.truthy()? || st.get(c"scheduled")?.truthy()? {
        return bad(p, 409, "restart already in progress", None);
    }
    let body = p.get(c"req")?.get(c"body")?;
    let requested = if body.truthy()? {
        body.get(c"port")?
    } else {
        body
    };
    if !requested.undefined()?
        && (!integer(requested)? || requested.number()? < 1.0 || requested.number()? > 65535.0)
    {
        return bad(p, 400, "invalid restart port", Some("RESTART_PORT_INVALID"));
    }
    let body = p.get(c"req")?.get(c"body")?;
    if body.truthy()?
        && !body.get(c"expectedPid")?.undefined()?
        && !body
            .get(c"expectedPid")?
            .equals(root(p)?.get(c"process")?.get(c"ppid")?)?
    {
        return bad(
            p,
            409,
            "gateway identity changed",
            Some("RESTART_IDENTITY_CHANGED"),
        );
    }
    let mut active = 0.0;
    call(dep(p, c"chatSessions")?, c"values", &[])?.for_each(|cs| {
        if cs.truthy()?
            && cs.get(c"isStreaming")?.truthy()?
            && date_now(p)?.number()? - or(cs.get(c"lastStreamAt")?, num(p, 0.0)?)?.number()?
                < 600000.0
        {
            active += 1.0;
        }
        Ok(())
    })?;
    if !callable(dep(p, c"desktopExit")?)? {
        return bad(
            p,
            503,
            "restart shutdown is not wired",
            Some("RESTART_UNWIRED"),
        );
    }
    st.set(c"scheduled", flag(p, true)?)?;
    st.set(c"at", date_now(p)?)?;
    let p = copy(
        p,
        &[
            ("scheduledAt", st.get(c"at")?),
            ("activeStreaming", num(p, active)?),
        ],
    )?;
    let scheduled = (|| {
        let options = fields(
            p,
            &[
                ("spawn", dep(p, c"spawn")?),
                ("rootDir", dep(p, c"rootDir")?),
                ("dataDir", dep(p, c"dataDir")?),
                ("port", run(p, c"getPort")?),
                (
                    "targetPort",
                    if requested.nullish()? {
                        run(p, c"getPort")?
                    } else {
                        requested
                    },
                ),
                ("host", run(p, c"getHost")?),
                ("env", root(p)?.get(c"process")?.get(c"env")?),
            ],
        )?;
        let pending = dep(p, c"scheduleRestart")?.call_plain(&[options])?;
        let chained = call(
            pending,
            c"then",
            &[function(p, "scheduled", 1, 1, success)?],
        )?;
        call(
            chained,
            c"catch",
            &[function(p, "scheduleFailed", 1, 1, |p, a| {
                failure(p, a[0], false)?;
                undef(p)
            })?],
        )
    })();
    if let Err(error) = scheduled {
        return failure(p, caught_value(p, error)?, true);
    }
    undef(p)
}
fn desktop(p: L<'_>) -> Result<L<'_>> {
    if !run(p, c"isDesktopMode")?.truthy()? || !callable(dep(p, c"desktopExit")?)? {
        return reply(
            p,
            404,
            fields(
                p,
                &[
                    ("error", text(p, "not found")?),
                    ("requestId", p.get(c"req")?.get(c"id")?),
                ],
            )?,
        );
    }
    if run(p, c"getShuttingDown")?.truthy()? {
        return bad(p, 409, "shutdown already in progress", None);
    }
    call(
        dep(p, c"log")?,
        c"log",
        &[text(
            p,
            "[multicc] /api/desktop-shutdown: desktop mode — graceful shutdown requested",
        )?],
    )?;
    schedule_exit(p, true)?;
    reply(
        p,
        202,
        fields(
            p,
            &[
                ("ok", flag(p, true)?),
                ("status", text(p, "shutting-down")?),
            ],
        )?,
    )
}
fn mount<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    for (path, is_desktop) in [("/api/restart", false), ("/api/desktop-shutdown", true)] {
        let p = copy(p, &[("desktop", flag(p, is_desktop)?)])?;
        call(
            a[0],
            c"post",
            &[
                text(p, path)?,
                function(p, "restartRoute", 2, 2, |p, a| {
                    let p = copy(p, &[("req", a[0]), ("res", a[1])])?;
                    if p.get(c"desktop")?.truthy()? {
                        desktop(p)
                    } else {
                        restart(p)
                    }
                })?,
            ],
        )?;
    }
    undef(p)
}
fn create<'a>(ports: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let d = obj(ports)?;
    for key in [
        c"chatSessions",
        c"spawn",
        c"rootDir",
        c"dataDir",
        c"getPort",
        c"getHost",
        c"scheduleRestart",
        c"getShuttingDown",
        c"log",
        c"isDesktopMode",
        c"desktopExit",
    ] {
        let v = a[0].get(key)?;
        let v = if !v.undefined()? {
            v
        } else {
            match key.to_bytes() {
                b"dataDir" => d.get(c"rootDir")?,
                b"log" => ports.get(c"console")?,
                b"scheduleRestart" => ports.get(c"scheduleRestart")?,
                b"getPort" => function(ports, "getPort", 0, 0, |p, _| {
                    num(
                        p,
                        p.get(c"process")?
                            .get(c"env")?
                            .get(c"PORT")?
                            .explicit_number()?,
                    )
                })?,
                b"getHost" => {
                    let host = with_default(a[0].get(c"bindHost")?, text(ports, "127.0.0.1")?)?;
                    function(host, "getHost", 0, 0, |host, _| Ok(host))?
                }
                b"isDesktopMode" => function(ports, "isDesktopMode", 0, 0, |p, _| {
                    let value = or(
                        p.get(c"process")?.get(c"env")?.get(c"MULTICC_DESKTOP")?,
                        text(p, "")?,
                    )?
                    .clean_text()?;
                    call(regex(p, "^(1|true|yes|on)$", "i")?, c"test", &[value])
                })?,
                _ => v,
            }
        };
        d.set(key, v)?;
    }
    let p = fields(
        ports,
        &[
            ("ports", ports),
            ("deps", d),
            (
                "state",
                fields(
                    ports,
                    &[("scheduled", flag(ports, false)?), ("at", num(ports, 0.0)?)],
                )?,
            ),
        ],
    )?;
    methods(p, &[("mountRoutes", 1, mount)])
}
#[napi]
pub fn server_restart_route_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(methods(
        L::new(&env, ports),
        &[("createServerRestartRoute", 1, create)],
    )?
    .raw())
}

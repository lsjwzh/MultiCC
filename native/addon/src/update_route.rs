//! Update route policy and live scheduling state. Existing updater IO/process
//! ports are retained without moving its implementation into this route.
use crate::event_push_ports::util::*;
use napi_derive::napi;
use std::ffi::CStr;
const TTL: f64 = 20000.0;
fn dep<'a>(p: L<'a>, k: &CStr) -> Result<L<'a>> {
    p.get(c"deps")?.get(k)
}
fn run<'a>(p: L<'a>, k: &CStr) -> Result<L<'a>> {
    dep(p, k)?.call_plain(&[])
}
fn reset(p: L<'_>) -> Result<()> {
    let st = p.get(c"state")?;
    st.set(c"scheduled", flag(p, false)?)?;
    st.set(c"at", num(p, 0.0)?)
}
fn expire(p: L<'_>) -> Result<()> {
    let st = p.get(c"state")?;
    if st.get(c"scheduled")?.truthy()? && run(p, c"now")?.number()? - st.get(c"at")?.number()? > TTL
    {
        reset(p)?;
    }
    Ok(())
}
fn log_error(p: L<'_>, message: &str, error: L<'_>, key: &CStr) -> Result<()> {
    call(
        dep(p, c"log")?,
        c"error",
        &[
            text(p, message)?,
            if error.truthy()? {
                error.get(key)?
            } else {
                error
            },
        ],
    )?;
    Ok(())
}
fn status_now(p: L<'_>) -> Result<L<'_>> {
    let result = (|| {
        root(p)?.get(c"readUpdateStatus")?.call_plain(&[fields(
            p,
            &[("rootDir", dep(p, c"rootDir")?), ("now", dep(p, c"now")?)],
        )?])
    })();
    match result {
        Ok(v) => Ok(v),
        Err(e) => {
            log_error(
                p,
                "[multicc] /api/update/status: could not read update state",
                caught_value(p, e)?,
                c"message",
            )?;
            fields(
                p,
                &[
                    ("state", text(p, "unknown")?),
                    ("running", flag(p, false)?),
                    ("exitCode", p.from_value(&V::Null)?),
                    ("tail", text(p, "")?),
                ],
            )
        }
    }
}
fn status(p: L<'_>) -> Result<L<'_>> {
    expire(p)?;
    let current = status_now(p)?;
    let st = p.get(c"state")?;
    if st.get(c"scheduled")?.truthy()? && !current.get(c"running")?.truthy()? {
        copy(
            current,
            &[
                ("state", text(p, "scheduled")?),
                ("running", flag(p, true)?),
                ("scheduled", flag(p, true)?),
                ("startedAt", iso(st.get(c"at")?)?),
            ],
        )
    } else {
        copy(current, &[("scheduled", flag(p, false)?)])
    }
}
fn kind(p: L<'_>) -> Result<L<'_>> {
    // The original try also covers isDesktopMode; on failure it retries that port.
    let attempt = (|| {
        if run(p, c"isStandalone")?.truthy()? {
            text(p, "standalone")
        } else {
            text(
                p,
                if run(p, c"isDesktopMode")?.truthy()? {
                    "desktop"
                } else {
                    "git"
                },
            )
        }
    })();
    match attempt {
        Ok(v) => Ok(v),
        Err(e) => {
            caught_value(p, e)?;
            text(
                p,
                if run(p, c"isDesktopMode")?.truthy()? {
                    "desktop"
                } else {
                    "git"
                },
            )
        }
    }
}
fn reply<'a>(p: L<'a>, code: i32, body: L<'a>) -> Result<L<'a>> {
    send(p.get(c"res")?, Some(code), body)
}
fn rollback(p: L<'_>) -> Result<bool> {
    if p.get(c"state")?
        .get(c"at")?
        .equals(p.get(c"scheduledAt")?)?
    {
        reset(p)?;
        Ok(true)
    } else {
        Ok(false)
    }
}
fn failed<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    rollback(p)?;
    log_error(
        p,
        "[multicc] /api/update: could not start update",
        a[0],
        c"message",
    )?;
    let code =
        if a[0].truthy()? && matches(or(a[0].get(c"code")?, text(p, "")?)?, "^UPDATE_[A-Z_]+$")? {
            a[0].get(c"code")?
        } else {
            text(p, "UPDATE_START_FAILED")?
        };
    reply(
        p,
        503,
        fields(
            p,
            &[
                ("error", text(p, "update could not be started")?),
                ("code", code),
                ("requestId", p.get(c"req")?.get(c"id")?),
            ],
        )?,
    )
}
fn launch(p: L<'_>) -> Result<L<'_>> {
    let st = p.get(c"state")?;
    st.set(c"scheduled", flag(p, true)?)?;
    st.set(c"at", run(p, c"now")?)?;
    let p = copy(p, &[("scheduledAt", st.get(c"at")?)])?;
    let mut active = 0.0;
    let sessions = dep(p, c"chatSessions")?;
    if sessions.truthy()? && callable(sessions.get(c"values")?)? {
        call(sessions, c"values", &[])?.for_each(|cs| {
            if cs.truthy()?
                && cs.get(c"isStreaming")?.truthy()?
                && run(p, c"now")?.number()?
                    - or(cs.get(c"lastStreamAt")?, num(p, 0.0)?)?.number()?
                    < 600000.0
            {
                active += 1.0;
            }
            Ok(())
        })?;
    }
    let p = copy(p, &[("activeStreaming", num(p, active)?)])?;
    let pending = (|| {
        let options = fields(
            p,
            &[
                ("spawn", dep(p, c"spawn")?),
                (
                    "getChildProxyEnv",
                    p.get(c"originalDeps")?.get(c"getChildProxyEnv")?,
                ),
                ("rootDir", dep(p, c"rootDir")?),
                ("force", p.get(c"force")?),
                ("targetVersion", p.get(c"targetVersion")?),
                ("port", run(p, c"getPort")?),
                ("env", root(p)?.get(c"process")?.get(c"env")?),
                ("log", dep(p, c"log")?),
                (
                    "onFailure",
                    function(p, "onFailure", 1, 1, |p, a| {
                        if rollback(p)? {
                            log_error(
                                p,
                                "[multicc] /api/update: scheduling state reset after child failure",
                                a[0],
                                c"code",
                            )?;
                        }
                        undef(p)
                    })?,
                ),
            ],
        )?;
        root(p)?.get(c"startDetachedUpdate")?.call_plain(&[options])
    })();
    let pending = match pending {
        Ok(v) => v,
        Err(e) => return failed(p, &mut [caught_value(p, e)?]),
    };
    // Catch only the awaited launch, not exceptions from the success response.
    let settled = call(
        resolved(pending)?,
        c"then",
        &[
            function(p, "started", 1, 1, |p, _| {
                reply(
                    p,
                    202,
                    fields(
                        p,
                        &[
                            ("ok", flag(p, true)?),
                            ("status", text(p, "started")?),
                            ("force", p.get(c"force")?),
                            ("activeStreaming", p.get(c"activeStreaming")?),
                            ("targetVersion", p.get(c"targetVersion")?),
                        ],
                    )?,
                )
            })?,
            function(p, "failed", 1, 1, failed)?,
        ],
    )?;
    Ok(settled)
}
fn version_failed<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    log_error(
        p,
        "[multicc] /api/update: could not resolve target version",
        a[0],
        c"message",
    )?;
    launch(p)
}
fn post(p: L<'_>) -> Result<L<'_>> {
    expire(p)?;
    if run(p, c"getShuttingDown")?.truthy()? {
        return reply(
            p,
            409,
            fields(p, &[("error", text(p, "server is shutting down")?)])?,
        );
    }
    if run(p, c"isDesktopMode")?.truthy()? && !eq(kind(p)?, "standalone")? {
        return reply(p,409,fields(p,&[("error",text(p,"this MultiCC runs inside the desktop app; install a new desktop release to update")?),("code",text(p,"DESKTOP_UPDATE_UNSUPPORTED")?),("requestId",p.get(c"req")?.get(c"id")?)])?);
    }
    let current = status_now(p)?;
    if p.get(c"state")?.get(c"scheduled")?.truthy()? || current.get(c"running")?.truthy()? {
        return reply(
            p,
            409,
            fields(
                p,
                &[
                    ("error", text(p, "update already in progress")?),
                    ("status", current),
                ],
            )?,
        );
    }
    let body = p.get(c"req")?.get(c"body")?;
    let force = if body.truthy()? {
        let f = body.get(c"force")?;
        f.equals(flag(p, true)?)? || f.equals(text(p, "true")?)? || f.equals(num(p, 1.0)?)?
    } else {
        false
    };
    let k = kind(p)?;
    let p = copy(
        p,
        &[
            ("force", flag(p, force)?),
            ("targetVersion", p.from_value(&V::Null)?),
        ],
    )?;
    if eq(k, "standalone")?
        && dep(p, c"fs")?.truthy()?
        && dep(p, c"path")?.truthy()?
        && dep(p, c"https")?.truthy()?
        && dep(p, c"gitRun")?.truthy()?
    {
        let info = (|| {
            root(p)?.get(c"resolveVersionInfo")?.call_plain(&[pick(
                p.get(c"deps")?,
                &[c"fs", c"path", c"https", c"gitRun", c"rootDir"],
            )?])
        })();
        let info = match info {
            Ok(v) => v,
            Err(e) => return version_failed(p, &mut [caught_value(p, e)?]),
        };
        return call(
            resolved(info)?,
            c"then",
            &[
                function(p, "versionReady", 1, 1, |p, a| {
                    let selected = (|| {
                        let latest = a[0].get(c"latestVersion")?;
                        let target = if latest.truthy()? {
                            latest
                        } else {
                            or(a[0].get(c"current")?, p.from_value(&V::Null)?)?
                        };
                        p.set(c"targetVersion", target)
                    })();
                    if let Err(e) = selected {
                        return version_failed(p, &mut [caught_value(p, e)?]);
                    }
                    launch(p)
                })?,
                function(p, "versionFailed", 1, 1, version_failed)?,
            ],
        );
    }
    launch(p)
}
fn mount<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    call(
        a[0],
        c"get",
        &[
            text(p, "/api/update/status")?,
            function(p, "updateStatus", 2, 2, |p, a| {
                let body = status(p)?;
                let body = copy(body, &[("kind", kind(p)?)])?;
                send(a[1], None, body)?;
                undef(p)
            })?,
        ],
    )?;
    call(
        a[0],
        c"post",
        &[
            text(p, "/api/update")?,
            function(p, "update", 2, 2, |p, a| {
                async_result(p, || post(copy(p, &[("req", a[0]), ("res", a[1])])?))
            })?,
        ],
    )?;
    undef(p)
}
fn create<'a>(ports: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let source = or(a[0], obj(ports)?)?;
    let d = pick(
        source,
        &[
            c"chatSessions",
            c"spawn",
            c"rootDir",
            c"getShuttingDown",
            c"log",
            c"now",
            c"isDesktopMode",
            c"isStandalone",
            c"getPort",
            c"fs",
            c"path",
            c"https",
            c"gitRun",
        ],
    )?;
    let p = fields(
        ports,
        &[
            ("ports", ports),
            ("deps", d),
            ("originalDeps", source),
            (
                "state",
                fields(
                    ports,
                    &[("scheduled", flag(ports, false)?), ("at", num(ports, 0.0)?)],
                )?,
            ),
        ],
    )?;
    for key in [
        c"getShuttingDown",
        c"log",
        c"now",
        c"isDesktopMode",
        c"isStandalone",
        c"getPort",
    ] {
        if !d.get(key)?.undefined()? {
            continue;
        }
        let v = match key.to_bytes() {
            b"log" => ports.get(c"console")?,
            b"now" => p.global()?.get(c"Date")?.get(c"now")?,
            b"getShuttingDown" => function(p, "getShuttingDown", 0, 0, |p, _| flag(p, false))?,
            b"getPort" => function(p, "getPort", 0, 0, |p, _| p.from_value(&V::Null))?,
            b"isStandalone" => function(p, "isStandalone", 0, 0, |p, _| {
                flag(
                    p,
                    root(p)?
                        .get(c"detectStandaloneUpdate")?
                        .call_plain(&[fields(p, &[("rootDir", dep(p, c"rootDir")?)])?])?
                        .truthy()?,
                )
            })?,
            _ => function(p, "isDesktopMode", 0, 0, |p, _| {
                let value = or(
                    root(p)?
                        .get(c"process")?
                        .get(c"env")?
                        .get(c"MULTICC_DESKTOP")?,
                    text(p, "")?,
                )?
                .clean_text()?;
                call(regex(p, "^(1|true|yes|on)$", "i")?, c"test", &[value])
            })?,
        };
        d.set(key, v)?;
    }
    if !callable(dep(p, c"spawn")?)? {
        return Err(p.type_error("update route requires spawn"));
    }
    if !dep(p, c"rootDir")?.truthy()? {
        return Err(p.type_error("update route requires rootDir"));
    }
    methods(
        p,
        &[("mountRoutes", 1, mount), ("status", 0, |p, _| status(p))],
    )
}
#[napi]
pub fn update_route_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let api = methods(p, &[("createUpdateRoute", 1, create)])?;
    api.set(c"UPDATE_FLAG_TTL_MS", num(p, TTL)?)?;
    Ok(api.raw())
}

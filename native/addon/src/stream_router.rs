//! Cross-protocol close barriers and workspace residency; callbacks retain live backend handles.
use crate::host_api::*;
use napi_derive::napi;
use std::ffi::CStr;
fn map_get<'a>(s: L<'a>, key: &CStr, name: L<'a>) -> Result<L<'a>> {
    call(s.get(key)?, c"get", &[name])
}
fn map_delete<'a>(s: L<'a>, key: &CStr, name: L<'a>) -> Result<()> {
    call(s.get(key)?, c"delete", &[name])?;
    Ok(())
}
fn backend<'a>(s: L<'a>, name: L<'a>) -> Result<L<'a>> {
    let mode = map_get(s, c"modes", name)?;
    s.get(if mode.is_string("sdk")? {
        c"sdk"
    } else if mode.is_string("app-server")? {
        c"appServer"
    } else {
        c"legacy"
    })
}
fn optional_call<'a>(obj: L<'a>, key: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    if callable(obj.optional(key)?)? {
        call(obj, key, args)
    } else {
        undef(obj)
    }
}
fn busy(s: L<'_>) -> Result<L<'_>> {
    let e = error_value(s, "workspace_busy")?;
    e.set(c"code", text(s, "workspace_busy")?)?;
    Err(e.throw_error())
}
fn join<'a>(s: L<'a>, name: L<'a>, opts: L<'a>) -> Result<L<'a>> {
    let entry = map_get(s, c"barriers", name)?;
    if !entry.truthy()? {
        return resolved(fields(
            s,
            &[("closed", flag(s, true)?), ("hadProcess", flag(s, false)?)],
        )?);
    }
    if entry.get(c"promise")?.truthy()? {
        return entry.get(c"promise");
    }
    let selected = entry.get(c"selected")?;
    let stopped = async_result(entry, || {
        let method =
            if entry.get(c"joinOnly")?.truthy()? && callable(selected.get(c"waitForClose")?)? {
                c"waitForClose"
            } else {
                c"closeAndWait"
            };
        let v = call(selected, method, &[name, opts])?;
        if optional_call(selected, c"isClosing", &[name])?.truthy()?
            || !optional_call(selected, c"status", &[name])?.truthy()?
        {
            entry.set(c"joinOnly", flag(s, true)?)?;
        }
        Ok(v)
    })?;
    let f = fields(s, &[("state", s), ("name", name), ("entry", entry)])?;
    let promise = then(stopped, f, |f, a| {
        let s = f.get(c"state")?;
        let name = f.get(c"name")?;
        let entry = f.get(c"entry")?;
        if !a[0].optional(c"closed")?.is_true()? {
            let e = error_value(s, "process exit unconfirmed")?;
            e.set(c"code", text(s, "workspace_busy")?)?;
            return Err(e.throw_error());
        }
        if map_get(s, c"barriers", name)?.equals(entry)? {
            map_delete(s, c"barriers", name)?;
        }
        let selected = entry.get(c"selected")?;
        if entry.get(c"dispose")?.truthy()?
            && backend(s, name)?.equals(selected)?
            && !call(selected, c"status", &[name])?.truthy()?
        {
            map_delete(s, c"modes", name)?;
            map_delete(s, c"used", name)?;
            call(s.get(c"residency")?, c"forget", &[name])?;
        }
        Ok(a[0])
    })?;
    let promise = recover(promise, entry, |entry, a| {
        entry.set(c"promise", null(entry)?)?;
        Err(a[0].throw_error())
    })?;
    entry.set(c"promise", promise)?;
    call(
        promise,
        c"catch",
        &[function(s, "ignoreCloseFailure", 0, 0, |s, _| undef(s))?],
    )?;
    Ok(promise)
}
fn close_backend<'a>(
    s: L<'a>,
    name: L<'a>,
    selected: L<'a>,
    opts: L<'a>,
    dispose: bool,
) -> Result<L<'a>> {
    let prev = map_get(s, c"barriers", name)?;
    if prev.truthy()? {
        if prev.get(c"selected")?.equals(selected)? {
            if dispose {
                prev.set(c"dispose", flag(s, true)?)?;
            }
            return join(s, name, opts);
        }
        let f = fields(
            s,
            &[
                ("state", s),
                ("name", name),
                ("selected", selected),
                ("opts", opts),
                ("dispose", flag(s, dispose)?),
            ],
        )?;
        return then(join(s, name, opts)?, f, |f, _| {
            close_backend(
                f.get(c"state")?,
                f.get(c"name")?,
                f.get(c"selected")?,
                f.get(c"opts")?,
                f.get(c"dispose")?.truthy()?,
            )
        });
    }
    call(
        s.get(c"barriers")?,
        c"set",
        &[
            name,
            fields(
                s,
                &[
                    ("selected", selected),
                    ("dispose", flag(s, dispose)?),
                    ("promise", null(s)?),
                ],
            )?,
        ],
    )?;
    join(s, name, opts)
}
fn ensure<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let name = a[0];
    let cfg = a[1];
    let f = fields(s, &[("state", s), ("name", name)])?;
    let retire = if cfg.get(c"relocateWhenIdle")?.truthy()? {
        function(f, "retire", 0, 0, |f, _| {
            let s = f.get(c"state")?;
            let name = f.get(c"name")?;
            let p = close_backend(s, name, backend(s, name)?, undef(s)?, false)?;
            recover(p, s, |s, _| undef(s))
        })?
    } else {
        undef(s)?
    };
    call(
        s.get(c"residency")?,
        c"track",
        &[
            name,
            cfg.get(c"cwd")?,
            cfg.get(c"onWorkspaceActivity")?,
            retire,
        ],
    )?;
    let mode = cfg.get(c"streamBackend")?;
    let mode = if mode.is_string("app-server")?
        || mode.is_string("zcode-app-server")?
        || mode.is_string("agy-stream-json")?
    {
        "app-server"
    } else if cfg.get(c"sdkOptions")?.truthy()? {
        "sdk"
    } else {
        "legacy"
    };
    if call(s.get(c"modes")?, c"has", &[name])?.truthy()?
        && !map_get(s, c"modes", name)?.is_string(mode)?
    {
        if call(s.get(c"barriers")?, c"has", &[name])?.truthy()? {
            return busy(s);
        }
        let p = close_backend(s, name, backend(s, name)?, undef(s)?, false)?;
        recover(p, s, |s, _| undef(s))?;
    }
    call(s.get(c"modes")?, c"set", &[name, text(s, mode)?])?;
    call(
        s.get(c"used")?,
        c"set",
        &[name, call(s.global()?.get(c"Date")?, c"now", &[])?],
    )?;
    call(backend(s, name)?, c"ensure", &[name, cfg])
}
fn send_ready<'a>(f: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let s = f.get(c"state")?;
    let name = f.get(c"name")?;
    let residency = s.get(c"residency")?;
    call(residency, c"assertSend", &[name])?;
    call(residency, c"activity", &[name])?;
    call(
        s.get(c"used")?,
        c"set",
        &[name, call(s.global()?.get(c"Date")?, c"now", &[])?],
    )?;
    let b = backend(s, name)?;
    call(b.get(c"send")?, c"apply", &[b, f.get(c"args")?])
}
fn send<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(s, || {
        let name = a[0];
        let residency = s.get(c"residency")?;
        call(residency, c"assertSend", &[name])?;
        let count = fallback(map_get(s, c"pending", name)?, V::Number(0.))?.number()? + 1.;
        call(s.get(c"pending")?, c"set", &[name, num(s, count)?])?;
        let args = array(s)?;
        call(args, c"push", a)?;
        let f = fields(s, &[("state", s), ("name", name), ("args", args)])?;
        let action = async_result(f, || {
            if call(s.get(c"barriers")?, c"has", &[name])?.truthy()? {
                then(join(s, name, undef(s)?)?, f, send_ready)
            } else {
                // No await on the original fast path: cancel in this same
                // JavaScript turn must already see the backend's queued send.
                send_ready(f, &mut [])
            }
        })?;
        call(
            action,
            c"finally",
            &[function(f, "sent", 0, 0, |f, _| {
                let s = f.get(c"state")?;
                let name = f.get(c"name")?;
                let count = fallback(map_get(s, c"pending", name)?, V::Number(1.))?.number()? - 1.;
                if count != 0. {
                    call(s.get(c"pending")?, c"set", &[name, num(s, count)?])?;
                } else {
                    map_delete(s, c"pending", name)?;
                }
                undef(s)
            })?],
        )
    })
}
fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let s = fields(p, &[("legacy", a[0]), ("sdk", a[1]), ("appServer", a[2])])?;
    for k in [c"modes", c"barriers", c"used", c"pending"] {
        s.set(k, p.global()?.get(c"Map")?.construct(&[])?)?;
    }
    let ports = methods(
        s,
        &[
            ("status", 1, |s, a| {
                call(backend(s, a[0])?, c"status", &[a[0]])
            }),
            ("closeAndWait", 1, |s, a| {
                close_backend(s, a[0], backend(s, a[0])?, undef(s)?, true)
            }),
            ("pending", 1, |s, a| {
                let e = map_get(s, c"barriers", a[0])?;
                let closing = e.optional(c"promise")?.truthy()?
                    || (e.truthy()?
                        && optional_call(e.get(c"selected")?, c"isClosing", &[a[0]])?.truthy()?);
                num(
                    s,
                    fallback(map_get(s, c"pending", a[0])?, V::Number(0.))?.number()?
                        + if closing { 1. } else { 0. },
                )
            }),
        ],
    )?;
    s.set(
        c"residency",
        call(p, c"createWorkspaceResidency", &[ports])?,
    )?;
    let api = methods(
        s,
        &[
            ("ensure", 2, ensure),
            ("close", 1, |s, a| {
                close_backend(s, a[0], backend(s, a[0])?, undef(s)?, true)
            }),
            ("closeAndWait", 2, |s, a| {
                close_backend(s, a[0], backend(s, a[0])?, a[1], true)
            }),
            ("settle", 1, |s, a| join(s, a[0], undef(s)?)),
            ("parkWorkspace", 2, |s, a| {
                let result = call(s.get(c"residency")?, c"park", a)?;
                if result.get(c"parked")?.is_true()? {
                    s.catch(|| optional_call(backend(s, a[0])?, c"releaseWriterLease", &[a[0]]))?;
                }
                Ok(result)
            }),
            ("claimWorkspace", 3, |s, a| {
                let f = fields(
                    s,
                    &[
                        ("state", s),
                        ("name", a[0]),
                        ("workspace", a[1]),
                        ("opts", a[2]),
                    ],
                )?;
                async_result(s, || {
                    then(join(s, a[0], undef(s)?)?, f, |f, _| {
                        let s = f.get(c"state")?;
                        let name = f.get(c"name")?;
                        let opts = f.get(c"opts")?;
                        if !opts.optional(c"exclusive")?.is_true()? {
                            optional_call(backend(s, name)?, c"acquireWriterLease", &[name])?;
                        }
                        let r = async_result(s, || {
                            call(
                                s.get(c"residency")?,
                                c"claim",
                                &[name, f.get(c"workspace")?, opts],
                            )
                        })?;
                        recover(r, f, |f, a| {
                            let s = f.get(c"state")?;
                            let name = f.get(c"name")?;
                            s.catch(|| {
                                optional_call(backend(s, name)?, c"releaseWriterLease", &[name])
                            })?;
                            Err(a[0].throw_error())
                        })
                    })
                })
            }),
            ("residents", 0, |s, _| {
                let warm = array(s)?;
                let modes = call(s.global()?.get(c"Array")?, c"from", &[s.get(c"modes")?])?;
                modes.for_each(|entry| {
                    let name = entry.element(0)?;
                    let status = optional_call(backend(s, name)?, c"status", &[name])?;
                    if !status.truthy()? {
                        if !call(s.get(c"barriers")?, c"has", &[name])?.truthy()? {
                            map_delete(s, c"modes", name)?;
                            map_delete(s, c"used", name)?;
                        }
                        return Ok(());
                    }
                    if !status.get(c"alive")?.truthy()? {
                        return Ok(());
                    }
                    let r = fields(
                        s,
                        &[
                            ("name", name),
                            ("mode", entry.element(1)?),
                            ("busy", flag(s, status.get(c"busy")?.truthy()?)?),
                            ("queued", fallback(status.get(c"queued")?, V::Number(0.))?),
                            (
                                "lastUsedAt",
                                fallback(map_get(s, c"used", name)?, V::Number(0.))?,
                            ),
                        ],
                    )?
                    .freeze()?;
                    call(warm, c"push", &[r])?;
                    Ok(())
                })?;
                Ok(warm)
            }),
            ("getTaskOutput", 2, |s, a| {
                let b = backend(s, a[0])?;
                if callable(b.get(c"getTaskOutput")?)? {
                    call(b, c"getTaskOutput", a)
                } else {
                    resolved(null(s)?)
                }
            }),
            ("stopTask", 2, |s, a| {
                let b = backend(s, a[0])?;
                if callable(b.get(c"stopTask")?)? {
                    call(b, c"stopTask", a)
                } else {
                    resolved(flag(s, false)?)
                }
            }),
            ("injectHeldTurn", 3, |s, a| {
                let b = backend(s, a[0])?;
                if callable(b.get(c"injectHeldTurn")?)? {
                    call(s.get(c"residency")?, c"assertSend", &[a[0]])?;
                    call(s.get(c"residency")?, c"activity", &[a[0]])?;
                    call(b, c"injectHeldTurn", a)
                } else {
                    resolved(flag(s, false)?)
                }
            }),
            ("heldTurn", 2, |s, a| {
                let b = backend(s, a[0])?;
                if callable(b.get(c"heldTurn")?)? {
                    call(b, c"heldTurn", a)
                } else {
                    null(s)
                }
            }),
        ],
    )?;
    let env = crate::host_methods::env(s);
    let send = crate::host_methods::variadic_method(&env, s, "send", 1, send)?;
    let send = L::from_raw(s.env(), send.raw());
    api.set(c"send", send)?;
    api.set(c"inject", send)?;
    for (name, key) in [
        ("cancel", c"cancel"),
        ("status", c"status"),
        ("isAlive", c"isAlive"),
        ("recycle", c"recycle"),
    ] {
        let method = crate::host_methods::variadic_method(&env, s, name, 1, move |s, a| {
            call(backend(s, a[0])?, key, a)
        })?;
        api.define_key(text(s, name)?, L::from_raw(s.env(), method.raw()))?;
    }
    Ok(api)
}
#[napi]
pub fn stream_router_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(methods(p, &[("createStreamRouter", 3, create)])?.raw())
}

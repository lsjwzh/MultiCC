use super::*;
pub(super) fn stop(s: L<'_>) -> Result<L<'_>> {
    if yes(s, c"stopping")? {
        return s.get(c"stopping");
    }
    let run = s.get(c"run")?;
    if !run.truthy()? {
        return resolved(undef(s)?);
    }
    s.set(c"run", null(s)?)?;
    clear_idle(s)?;
    let f = ctx(s, run, null(s)?)?;
    let p = then(run.get(c"initialized")?, f, |f, _| {
        let run = f.get(c"run")?;
        safe(run.optional(c"lane")?, c"closeInput", &[])?;
        if alive(run)? {
            safe(run.get(c"lane")?, c"kill", &[text(f, "SIGTERM")?])?;
            f.set(
                c"killer",
                timeout(
                    f,
                    function(run, "kill", 0, 0, |run, _| {
                        safe(run.get(c"lane")?, c"kill", &[text(run, "SIGKILL")?])
                    })?,
                    num(f, 1500.)?,
                    false,
                )?,
            )?;
        }
        then(run.optional(c"exited")?, f, |f, _| {
            let run = f.get(c"run")?;
            set(run, c"ended", true)?;
            opt(run.optional(c"relay")?, c"close", &[])
        })
    })?;
    let p = finalizer(p, f, |f, _| {
        let s = f.get(c"state")?;
        let run = f.get(c"run")?;
        call(f.global()?, c"clearTimeout", &[f.optional(c"killer")?])?;
        if yes(run, c"holdsKeepAlive")? {
            set(run, c"holdsKeepAlive", false)?;
            let factory = s.get(c"factory")?;
            let count = (n(factory, c"keepAliveCount")? - 1.).max(0.);
            factory.set(c"keepAliveCount", num(f, count)?)?;
            if count == 0. && yes(factory, c"keepAlive")? {
                call(f.global()?, c"clearInterval", &[factory.get(c"keepAlive")?])?;
                factory.set(c"keepAlive", null(f)?)?;
            }
        }
        safe(run, c"dispose", &[])?;
        safe(s.get(c"cfg")?, c"onDispose", &[])?;
        safe(s.get(c"cfg")?, c"onExit", &[])?;
        undef(f)
    })?;
    let p = finalizer(p, s, |s, _| {
        s.set(c"stopping", null(s)?)?;
        undef(s)
    })?;
    s.set(c"stopping", p)?;
    Ok(p)
}
fn eligible(s: L<'_>) -> Result<()> {
    if yes(s, c"disposed")? || yes(s.optional(c"current")?, c"cancelled")? {
        return Err(interrupted(s)?.throw_error());
    }
    Ok(())
}
fn annotate<'a>(s: L<'a>, run: L<'a>, cfg: L<'a>, token: L<'a>) -> Result<()> {
    if token.truthy()? && yes(run.get(c"lane")?, c"pid")? {
        let f = fields(s, &[("cfg", cfg), ("run", run), ("token", token)])?;
        call(
            s.global()?,
            c"setImmediate",
            &[function(f, "annotate", 0, 0, |f, _| {
                safe(
                    f.get(c"cfg")?,
                    c"annotateWriter",
                    &[
                        f.get(c"token")?,
                        f.get(c"run")?.optional(c"lane")?.optional(c"pid")?,
                    ],
                )
            })?],
        )?;
    }
    Ok(())
}
pub(super) fn annotate_live<'a>(s: L<'a>, run: L<'a>, token: L<'a>) -> Result<()> {
    annotate(s, run, s.get(c"cfg")?, token)
}
fn start(s: L<'_>) -> Result<L<'_>> {
    async_result(s, || {
        eligible(s)?;
        let cfg = s.get(c"cfg")?;
        let f = fields(s, &[("state", s), ("cfg", cfg), ("token", null(s)?)])?;
        let before = async_result(f, || {
            opt(
                cfg,
                c"beforeSpawn",
                &[fields(s, &[("sessionId", cfg.get(c"sessionId")?)])?],
            )
        })?;
        let ready = then(before, f, |f, _| {
            let s = f.get(c"state")?;
            let cfg = f.get(c"cfg")?;
            f.set(
                c"token",
                opt(
                    cfg,
                    c"acquireWriter",
                    &[fields(s, &[("sessionId", cfg.get(c"sessionId")?)])?],
                )?,
            )?;
            eligible(s)?;
            undef(f)
        })?;
        let ready = recover(ready, f, |f, a| {
            let cfg = f.get(c"cfg")?;
            if yes(f, c"token")? {
                safe(cfg, c"releaseWriter", &[f.get(c"token")?])?;
                f.set(c"token", null(f)?)?;
            }
            safe(cfg, c"onDispose", &[])?;
            Err(a[0].throw_error())
        })?;
        then(ready, f, |f, _| {
            let s = f.get(c"state")?;
            let cfg = f.get(c"cfg")?;
            let run = fields(
                s,
                &[
                    ("state", s),
                    ("queue", array(s)?),
                    ("cancelledHooks", s.global()?.get(c"Set")?.construct(&[])?),
                ],
            )?;
            run.set(c"initialized", deferred(run, c"ready")?)?;
            s.set(c"run", run)?;
            f.set(c"run", run)?;
            // Allocate the exit barrier before materialization: failed startup must release it as well.
            run.set(c"exited", deferred(run, c"resolveExit")?)?;
            run.set(c"writerLeaseToken", fallback(f.get(c"token")?, V::Null)?)?;
            then(run.get(c"exited")?, f, |f, _| {
                let run = f.get(c"run")?;
                let token = run.get(c"writerLeaseToken")?;
                run.set(c"writerLeaseToken", null(f)?)?;
                if token.truthy()? {
                    let owner = fields(f, &[("cfg", f.get(c"cfg")?), ("token", token)])?;
                    call(
                        f.get(c"state")?
                            .get(c"factory")?
                            .get(c"ports")?
                            .get(c"writerGroup")?,
                        c"whenGroupEmpty",
                        &[
                            run.optional(c"lane")?.optional(c"pid")?,
                            function(owner, "release", 0, 0, |f, _| {
                                safe(f.get(c"cfg")?, c"releaseWriter", &[f.get(c"token")?])
                            })?,
                        ],
                    )?;
                }
                undef(f)
            })?;
            let relay = async_result(f, || {
                if port(s, c"managedRoute", &[cfg.get(c"env")?])?.truthy()? {
                    port(s, c"createRouteRelay", &[])
                } else {
                    undef(s)
                }
            })?;
            let begun = then(relay, f, |f, a| {
                let s = f.get(c"state")?;
                let cfg = f.get(c"cfg")?;
                let run = f.get(c"run")?;
                let relay = a[0];
                run.set(c"relay", relay)?;
                if relay.truthy()? {
                    call(relay, c"bind", &[cfg.get(c"env")?])?;
                    for k in [c"routeUrl", c"routeToken"] {
                        run.set(
                            k,
                            cfg.get(c"env")?.get(if k == c"routeUrl" {
                                c"ANTHROPIC_BASE_URL"
                            } else {
                                c"ANTHROPIC_AUTH_TOKEN"
                            })?,
                        )?;
                    }
                }
                eligible(s)?;
                let materialized = port(
                    s,
                    c"laneOptions",
                    &[cfg, s.get(c"started")?, relay.optional(c"env")?],
                )?;
                run.set(c"dispose", materialized.get(c"dispose")?)?;
                run.set(c"fingerprint", port(s, c"fingerprint", &[cfg])?)?;
                run.set(c"vaultDigest", port(s, c"envDigest", &[cfg.get(c"env")?])?)?;
                run.set(c"model", cfg.get(c"sdkOptions")?.get(c"model")?)?;
                run.set(
                    c"contract",
                    null_default(cfg.get(c"spawnContract")?, V::Null)?,
                )?;
                let factory = s.get(c"factory")?;
                let command = if yes(factory, c"binary")? {
                    factory.get(c"binary")?
                } else {
                    port(s, c"bundledClaudeCodeBinary", &[])?
                };
                if !command.truthy()? {
                    return Err(
                        error_value(s, "Bundled Claude Code binary is not available")?
                            .throw_error(),
                    );
                }
                let admission = if yes(cfg, c"onBackgroundEvent")? {
                    port(
                        s,
                        c"createMonitorAdmission",
                        &[
                            function(s, "background", 1, 1, |s, a| {
                                call(s.get(c"cfg")?, c"onBackgroundEvent", a)
                            })?,
                            function(s, "prompt", 1, 1, |s, a| {
                                flag(s, s.optional(c"current")?.optional(c"text")?.equals(a[0])?)
                            })?,
                        ],
                    )?
                } else {
                    null(s)?
                };
                run.set(c"admission", admission)?;
                run.set(
                    c"lane",
                    call(
                        factory,
                        c"createLane",
                        &[function(run, "laneEvent", 1, 1, events::dispatch)?],
                    )?,
                )?;
                factory.set(
                    c"keepAliveCount",
                    num(s, n(factory, c"keepAliveCount")? + 1.)?,
                )?;
                if !yes(factory, c"keepAlive")? {
                    factory.set(
                        c"keepAlive",
                        call(
                            s.global()?,
                            c"setInterval",
                            &[
                                function(s, "keepAlive", 0, 0, |s, _| undef(s))?,
                                num(s, 1073741824.)?,
                            ],
                        )?,
                    )?;
                }
                set(run, c"holdsKeepAlive", true)?;
                let options = spread(materialized.get(c"config")?)?;
                options.set(c"binary", command)?;
                options.set(c"binaryArgs", factory.get(c"binaryArgs")?)?;
                call(
                    run.get(c"lane")?,
                    c"start",
                    &[json_call(s, c"stringify", options)?],
                )
            })?;
            let begun = then(begun, f, |f, a| {
                let run = f.get(c"run")?;
                let s = f.get(c"state")?;
                let started = json_call(s, c"parse", a[0])?;
                run.set(c"argv", started.get(c"argv")?)?;
                annotate(s, run, f.get(c"cfg")?, f.get(c"token")?)?;
                eligible(s)?;
                set(run, c"consuming", true)?;
                events::drain(run)?;
                Ok(run)
            })?;
            let begun = recover(begun, f, |f, a| {
                let run = f.get(c"run")?;
                safe(run, c"ready", &[])?;
                safe(run, c"resolveExit", &[])?;
                f.set(c"failure", a[0])?;
                then(stop(f.get(c"state")?)?, f, |f, _| {
                    Err(f.get(c"failure")?.throw_error())
                })
            })?;
            finalizer(begun, run, |run, _| safe(run, c"ready", &[]))
        })
    })
}
pub(super) fn pump(s: L<'_>) -> Result<L<'_>> {
    if yes(s, c"pumping")? || yes(s, c"current")? || yes(s, c"disposed")? {
        return resolved(undef(s)?);
    }
    set(s, c"pumping", true)?;
    let f = fields(s, &[("state", s)])?;
    let p = then(s.optional(c"stopping")?, f, |f, _| {
        let s = f.get(c"state")?;
        if yes(s, c"disposed")? {
            return undef(s);
        }
        if !yes(s.get(c"queue")?, c"length")? {
            if yes(s, c"recycleRequested")? && !bg(s)? {
                return then(stop(s)?, s, |s, _| {
                    set(s, c"recycleRequested", false)?;
                    undef(s)
                });
            }
            return undef(s);
        }
        let item = call(s.get(c"queue")?, c"shift", &[])?;
        s.set(c"current", item)?;
        f.set(c"item", item)?;
        f.set(c"epoch", num(s, n(item, c"epoch")?)?)?;
        item.set(c"pumpFinished", deferred(f, c"finishPump")?)?;
        clear_idle(s)?;
        let work = async_result(f, || {
            let cfg = item.get(c"cfg")?;
            if !s
                .get(c"cfg")?
                .get(c"sessionId")?
                .equals(cfg.get(c"sessionId")?)?
            {
                set(s, c"started", cfg.get(c"resume")?.is_true()?)?;
            }
            s.set(c"cfg", cfg)?;
            let run = s.get(c"run")?;
            if yes(run, c"lane")? && !alive(run)? {
                stop(s)
            } else {
                undef(s)
            }
        })?;
        let work = then(work, f, |f, _| {
            let s = f.get(c"state")?;
            let cfg = s.get(c"cfg")?;
            let drift = stale(s, s.get(c"run")?, cfg)?;
            if (yes(drift, c"routeChanged")?
                || yes(drift, c"configChanged")?
                || yes(s, c"recycleRequested")?)
                && bg(s)?
            {
                let e = error_value(s, "SDK background work still owns the process")?;
                e.set(c"code", text(s, "SDK_BACKGROUND_ACTIVE")?)?;
                return Err(e.throw_error());
            }
            if yes(drift, c"configChanged")?
                || yes(s, c"recycleRequested")?
                || (yes(drift, c"vaultStale")? && !bg(s)?)
            {
                then(stop(s)?, s, |s, _| {
                    set(s, c"recycleRequested", false)?;
                    undef(s)
                })
            } else {
                undef(s)
            }
        })?;
        let work = then(work, f, |f, _| {
            let s = f.get(c"state")?;
            if yes(s, c"run")? {
                s.get(c"run")
            } else {
                start(s)
            }
        })?;
        let work = then(work, f, |f, a| {
            let s = f.get(c"state")?;
            let run = a[0];
            f.set(c"run", run)?;
            eligible(s)?;
            opt(run.optional(c"relay")?, c"drain", &[])
        })?;
        let work = then(work, f, |f, _| {
            let s = f.get(c"state")?;
            let run = f.get(c"run")?;
            let cfg = s.get(c"cfg")?;
            if yes(run, c"relay")? {
                call(run.get(c"relay")?, c"bind", &[cfg.get(c"env")?])?;
                run.set(c"routeUrl", cfg.get(c"env")?.get(c"ANTHROPIC_BASE_URL")?)?;
                run.set(
                    c"routeToken",
                    cfg.get(c"env")?.get(c"ANTHROPIC_AUTH_TOKEN")?,
                )?;
            }
            let model = cfg.get(c"sdkOptions")?.get(c"model")?;
            if !run.get(c"model")?.equals(model)? {
                f.set(c"model", model)?;
                then(
                    call(run.get(c"lane")?, c"setModel", &[model])?,
                    f,
                    |f, _| {
                        f.get(c"run")?.set(c"model", f.get(c"model")?)?;
                        undef(f)
                    },
                )
            } else {
                undef(s)
            }
        })?;
        let work = then(work, f, |f, _| {
            let s = f.get(c"state")?;
            eligible(s)?;
            let item = f.get(c"item")?;
            safe(item, c"onTiming", &[text(s, "spawned")?])?;
            set(item, c"sent", true)?;
            call(
                f.get(c"run")?.get(c"lane")?,
                c"sendUser",
                &[user(s, item.get(c"text")?, port(s, c"randomUUID", &[])?)?],
            )
        })?;
        let work = then(work, f, |f, _| {
            safe(f.get(c"item")?, c"onTiming", &[text(f, "sent")?])
        })?;
        recover(work, f, |f, a| {
            let item = f.get(c"item")?;
            if n(item, c"epoch")? != f.get(c"epoch")?.number()? {
                return undef(f);
            }
            let s = f.get(c"state")?;
            f.set(c"failure", a[0])?;
            let p = if !a[0].optional(c"code")?.is_string("SDK_BACKGROUND_ACTIVE")? {
                stop(s)?
            } else {
                undef(s)?
            };
            then(p, f, |f, _| {
                settle(
                    f.get(c"state")?,
                    f.get(c"item")?,
                    f.get(c"failure")?,
                    undef(f)?,
                )?;
                undef(f)
            })
        })
    })?;
    finalizer(p, f, |f, _| {
        let s = f.get(c"state")?;
        set(s, c"pumping", false)?;
        safe(f, c"finishPump", &[])?;
        if !yes(s, c"disposed")? && !yes(s, c"current")? && yes(s.get(c"queue")?, c"length")? {
            later(s)?;
        }
        undef(s)
    })
}

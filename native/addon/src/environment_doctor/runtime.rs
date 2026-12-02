use super::*;
fn port(p: L<'_>) -> Result<L<'_>> {
    p.get(c"ports")
}
fn clock(p: L<'_>) -> Result<L<'_>> {
    p.get(c"clock")?.call_plain(&[])
}
fn snapshot(p: L<'_>) -> Result<L<'_>> {
    async_result(p, || {
        then(p.get(c"probe")?.call_plain(&[])?, p, |p, a| {
            let ports = port(p)?;
            let mut release = null(p)?;
            p.catch(|| {
                let value = call(
                    ports.get(c"fs")?,
                    c"readFileSync",
                    &[text(p, "/etc/os-release")?, text(p, "utf8")?],
                )?;
                let result = call(
                    regex(p, r#"^PRETTY_NAME="?([^"\n]*)"?"#, "m")?,
                    c"exec",
                    &[value],
                )?;
                if result.truthy()? {
                    release = or(result.element(1)?, null(p)?)?;
                }
                undef(p)
            })?;
            let dirs = call(
                string(or(p.get(c"pathEnv")?, text(p, "")?)?)?,
                c"split",
                &[ports.get(c"path")?.get(c"delimiter")?],
            )?;
            let seen = set(p)?;
            let service = array(p)?;
            dirs.for_each(|dir| {
                if dir.truthy()? && !has(seen, dir)? {
                    call(seen, c"add", &[dir])?;
                    let info = describe(ports, dir)?;
                    push(
                        service,
                        fields(
                            p,
                            &[
                                ("dir", dir),
                                ("exists", info.get(c"exists")?),
                                ("writable", flag(p, info.get(c"writable")?.truthy()?)?),
                            ],
                        )?,
                    )?;
                }
                Ok(())
            })?;
            let out = fields(
                p,
                &[
                    ("platform", p.get(c"platform")?),
                    ("release", release),
                    ("node", ports.get(c"process")?.get(c"version")?),
                ],
            )?;
            out.spread_from(a[0])?;
            out.set(c"servicePath", service)?;
            Ok(out)
        })
    })
}
fn recent<'a>(p: L<'a>, input: L<'a>) -> Result<L<'a>> {
    let items = array(p)?;
    if call(p.global()?.get(c"Array")?, c"isArray", &[input])?.truthy()? {
        slice(input, 0., Some(3.))?.for_each(|r| {
            if r.truthy()? && r.get(c"command")?.kind()? == sys::ValueType::napi_string {
                push(items, r)?;
            }
            Ok(())
        })?;
    }
    if length(items)? == 0 {
        return text(p, "");
    }
    let lines = array(p)?;
    items.for_each(|r| {
        let code = r.get(c"exitCode")?;
        let code = if code.nullish()? {
            text(p, "unknown")?
        } else {
            r.get(c"exitCode")?
        };
        let output = slice(string(or(r.get(c"output")?, text(p, "")?)?)?, -1500., None)?;
        push(
            lines,
            cat(
                p,
                &[
                    text(p, "$ ")?,
                    clip(port(p)?, r.get(c"command")?, 500.)?,
                    text(p, "\nexit=")?,
                    code,
                    text(p, "\n")?,
                    clip(port(p)?, output, 1500.)?,
                ],
            )?,
        )
    })?;
    cat(
        p,
        &[
            text(
                p,
                "\n# Commands the user already ran in the repair terminal (newest first)\n",
            )?,
            join(lines, "\n---\n")?,
            text(p, "\n")?,
        ],
    )
}
fn belt(ctx: L<'_>) -> Result<L<'_>> {
    let tools = parse(text(ctx, include_str!("../environment_doctor_tools.json"))?)?;
    tools.element(0)?.set(
        c"run",
        function(ctx, "run", 0, 0, |ctx, _| {
            then(snapshot(ctx.get(c"doctor")?)?, ctx, |ctx, a| {
                ctx.set(c"snapshot", a[0])?;
                Ok(a[0])
            })
        })?,
    )?;
    tools.element(1)?.set(
        c"run",
        function(ctx, "run", 1, 1, |ctx, a| {
            inspect(
                port(ctx.get(c"doctor")?)?,
                or(a[0].get(c"path")?, ctx.get(c"dir")?)?,
            )
        })?,
    )?;
    tools.element(2)?.set(
        c"run",
        function(ctx, "run", 1, 1, |ctx, a| {
            async_result(ctx, || {
                let p = ctx.get(c"doctor")?;
                let ports = port(p)?;
                let args = a[0];
                let bad = check(args.get(c"argv")?)?;
                if bad.truthy()? {
                    return Err(ctx
                        .global()?
                        .get(c"Error")?
                        .construct(&[bad])?
                        .throw_error());
                }
                let mut cwd = call(ports.get(c"os")?, c"homedir", &[])?;
                let dir = ctx.get(c"dir")?;
                if eq(args.get(c"cwd")?, "target")?
                    && dir.truthy()?
                    && eq(describe(ports, dir)?.get(c"type")?, "directory")?
                {
                    cwd = dir;
                }
                then(
                    p.get(c"exec")?.call_plain(&[args.get(c"argv")?, cwd])?,
                    ports,
                    |ports, a| {
                        let r = a[0];
                        let stderr = r.get(c"stderr")?;
                        let tail = if stderr.truthy()? {
                            cat(ports, &[text(ports, "\nSTDERR:\n")?, r.get(c"stderr")?])?
                        } else {
                            text(ports, "")?
                        };
                        clip(
                            ports,
                            cat(
                                ports,
                                &[
                                    text(ports, "exit=")?,
                                    r.get(c"code")?,
                                    text(ports, "\n")?,
                                    r.get(c"stdout")?,
                                    tail,
                                ],
                            )?,
                            8000.,
                        )
                    },
                )
            })
        })?,
    )?;
    tools.element(3)?.set(
        c"run",
        function(ctx, "run", 0, 0, |ctx, _| text(ctx, "ok"))?,
    )?;
    Ok(tools)
}
fn pretty(v: L<'_>) -> Result<L<'_>> {
    call(
        v.global()?.get(c"JSON")?,
        c"stringify",
        &[v, null(v)?, num(v, 1.)?],
    )
}
fn background(ctx: L<'_>) -> Result<L<'_>> {
    let job = async_result(ctx, || {
        let p = ctx.get(c"doctor")?;
        ctx.set(c"belt", belt(ctx)?)?;
        then(snapshot(p)?, ctx, |ctx, a| {
            ctx.set(c"snapshot", a[0])?;
            let p = ctx.get(c"doctor")?;
            let ports = port(p)?;
            let dir = ctx.get(c"dir")?;
            let fix = ctx.get(c"fix")?;
            let fix = if fix.kind()? == sys::ValueType::napi_string && fix.truthy()? {
                cat(
                    p,
                    &[
                        text(p, "Server repair code: ")?,
                        slice(fix, 0., Some(60.))?,
                        text(p, "\n")?,
                    ],
                )?
            } else {
                text(p, "")?
            };
            let user = cat(
                p,
                &[
                    text(p, "# Failure shown to the user\n")?,
                    clip(ports, ctx.get(c"failure")?, 2000.)?,
                    text(p, "\nDirectory being added: ")?,
                    or(dir, text(p, "(not given)")?)?,
                    text(p, "\n")?,
                    fix,
                    recent(p, ctx.get(c"recent")?)?,
                    text(p, "\n# Host snapshot\n")?,
                    clip(ports, pretty(a[0])?, 8000.)?,
                    text(p, "\n")?,
                ],
            )?;
            let user = if dir.truthy()? {
                cat(
                    p,
                    &[
                        user,
                        text(p, "\n# inspect_path(")?,
                        dir,
                        text(p, ")\n")?,
                        clip(ports, pretty(inspect(ports, dir)?)?, 8000.)?,
                        text(p, "\n")?,
                    ],
                )?
            } else {
                user
            };
            let language = if eq(ctx.get(c"lang")?, "en")? {
                "Write summary, rootCause, evidence, nextSteps and each command purpose in English, concisely."
            } else {
                "Write summary, rootCause, evidence, nextSteps and each command purpose in Simplified Chinese, concisely."
            };
            let resolved = ctx.get(c"resolved")?;
            let opts = fields(
                p,
                &[
                    ("target", resolved.get(c"target")?),
                    ("model", resolved.get(c"model")?),
                    ("system", text(p, &format!("{SYSTEM}\n\n{language}"))?),
                    ("user", user),
                    ("tools", ctx.get(c"belt")?),
                    ("maxTurns", p.get(c"maxTurns")?),
                    ("timeoutMs", num(p, 90000.)?),
                    ("signal", ctx.get(c"controller")?.get(c"signal")?),
                    (
                        "onEvent",
                        function(ctx, "onEvent", 1, 1, |ctx, a| {
                            if eq(a[0].get(c"type")?, "tool")? && !eq(a[0].get(c"name")?, "finish")?
                            {
                                push(
                                    ctx.get(c"run")?.get(c"steps")?,
                                    fields(
                                        ctx,
                                        &[
                                            ("name", a[0].get(c"name")?),
                                            ("at", clock(ctx.get(c"doctor")?)?),
                                        ],
                                    )?,
                                )?;
                            }
                            undef(ctx)
                        })?,
                    ),
                ],
            )?;
            then(p.get(c"loop")?.call_plain(&[opts])?, ctx, |ctx, a| {
                let p = ctx.get(c"doctor")?;
                let ports = port(p)?;
                let run = ctx.get(c"run")?;
                let result = a[0];
                run.set(c"turns", result.get(c"turns")?)?;
                let report = if result.get(c"report")?.truthy()? {
                    let snapshot = ctx.get(c"snapshot")?;
                    normalize(
                        ports,
                        result.get(c"report")?,
                        if snapshot.truthy()? {
                            snapshot.get(c"account")?
                        } else {
                            snapshot
                        },
                    )?
                } else {
                    null(ctx)?
                };
                run.set(c"report", report)?;
                run.set(
                    c"status",
                    text(
                        ctx,
                        if result.get(c"finished")?.truthy()? && report.truthy()? {
                            "done"
                        } else {
                            "incomplete"
                        },
                    )?,
                )?;
                if !run.get(c"report")?.truthy()? && result.get(c"text")?.truthy()? {
                    run.set(
                        c"report",
                        normalize(
                            ports,
                            fields(ctx, &[("summary", result.get(c"text")?)])?,
                            null(ctx)?,
                        )?,
                    )?;
                }
                undef(ctx)
            })
        })
    })?;
    let job = recover(job, ctx, |ctx, a| {
        let error = a[0];
        let run = ctx.get(c"run")?;
        let ports = port(ctx.get(c"doctor")?)?;
        let cancelled = error.truthy()? && error.get(c"cancelled")?.truthy()?;
        run.set(
            c"status",
            text(ctx, if cancelled { "cancelled" } else { "error" })?,
        )?;
        let cancelled = error.truthy()? && error.get(c"cancelled")?.truthy()?;
        let message = if cancelled {
            null(ctx)?
        } else {
            clip(
                ports,
                string(or(
                    if error.truthy()? {
                        error.get(c"message")?
                    } else {
                        error
                    },
                    error,
                )?)?,
                300.,
            )?
        };
        run.set(c"error", message)?;
        undef(ctx)
    })?;
    call(
        job,
        c"finally",
        &[function(ctx, "", 0, 0, |ctx, _| {
            let p = ctx.get(c"doctor")?;
            let run = ctx.get(c"run")?;
            run.set(c"finishedAt", clock(p)?)?;
            delete(p.get(c"controllers")?, run.get(c"id")?)?;
            undef(ctx)
        })?],
    )
}
fn start<'a>(p: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let options = with_default(options, obj(p)?)?;
    let error = options.get(c"error")?;
    let target = options.get(c"path")?;
    let fix = options.get(c"fix")?;
    let recent = options.get(c"recent")?;
    let lang = options.get(c"lang")?;
    let failure = if error.kind()? == sys::ValueType::napi_string {
        call(error, c"trim", &[])?
    } else {
        text(p, "")?
    };
    if !failure.truthy()? {
        return fields(
            p,
            &[
                ("ok", flag(p, false)?),
                ("status", num(p, 400.)?),
                ("code", text(p, "INVALID")?),
                ("error", text(p, "error text required")?),
            ],
        );
    }
    let runs = p.get(c"runs")?;
    let mut active = None;
    list(call(runs, c"values", &[])?)?.for_each(|run| {
        if active.is_none() && eq(run.get(c"status")?, "running")? {
            active = Some(run);
        }
        Ok(())
    })?;
    if let Some(run) = active {
        return fields(
            p,
            &[
                ("ok", flag(p, true)?),
                ("runId", run.get(c"id")?),
                ("reused", flag(p, true)?),
            ],
        );
    }
    let resolved = match p.get(c"resolveTarget")?.call_plain(&[]) {
        Ok(v) => v,
        Err(e) => {
            let e = caught_value(p, e)?;
            return fields(
                p,
                &[
                    ("ok", flag(p, false)?),
                    ("status", num(p, 503.)?),
                    ("code", text(p, "AUX_UNAVAILABLE")?),
                    ("error", string(or(e.get(c"message")?, e)?)?),
                ],
            );
        }
    };
    let ports = port(p)?;
    let path = ports.get(c"path")?;
    let dir = if target.kind()? == sys::ValueType::napi_string
        && call(path, c"isAbsolute", &[call(target, c"trim", &[])?])?.truthy()?
    {
        call(path, c"resolve", &[call(target, c"trim", &[])?])?
    } else {
        null(p)?
    };
    let id = cat(
        p,
        &[
            text(p, "env_")?,
            call(
                call(ports.get(c"crypto")?, c"randomBytes", &[num(p, 6.)?])?,
                c"toString",
                &[text(p, "hex")?],
            )?,
        ],
    )?;
    let run = fields(
        p,
        &[
            ("id", id),
            ("status", text(p, "running")?),
            ("startedAt", clock(p)?),
            ("finishedAt", null(p)?),
            ("steps", array(p)?),
            ("turns", num(p, 0.)?),
            ("report", null(p)?),
            ("error", null(p)?),
        ],
    )?;
    put(runs, id, run)?;
    while size(runs)? > 10. {
        let mut oldest = None;
        list(call(runs, c"values", &[])?)?.for_each(|r| {
            if oldest.is_none() && !eq(r.get(c"status")?, "running")? {
                oldest = Some(r);
            }
            Ok(())
        })?;
        let Some(oldest) = oldest else {
            break;
        };
        delete(runs, oldest.get(c"id")?)?;
    }
    let ctl = p.global()?.get(c"AbortController")?.construct(&[])?;
    put(p.get(c"controllers")?, id, ctl)?;
    let ctx = fields(
        p,
        &[
            ("doctor", p),
            ("run", run),
            ("controller", ctl),
            ("resolved", resolved),
            ("dir", dir),
            ("failure", failure),
            ("fix", fix),
            ("recent", recent),
            ("lang", lang),
            ("snapshot", null(p)?),
        ],
    )?;
    background(ctx)?;
    fields(p, &[("ok", flag(p, true)?), ("runId", id)])
}
pub(super) fn create<'a>(ports: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let options = with_default(options, obj(ports)?)?;
    let p = fields(ports, &[("ports", ports)])?;
    for key in [c"resolveTarget", c"probe"] {
        p.set(key, options.get(key)?)?;
    }
    let proc = ports.get(c"process")?;
    p.set(
        c"platform",
        with_default(options.get(c"platform")?, proc.get(c"platform")?)?,
    )?;
    let env = options.get(c"pathEnv")?;
    p.set(
        c"pathEnv",
        if env.undefined()? {
            proc.get(c"env")?.get(c"PATH")?
        } else {
            env
        },
    )?;
    p.set(
        c"exec",
        with_default(
            options.get(c"exec")?,
            function(ports, "execArgv", 2, 2, |ports, a| {
                exec_argv(ports, a[0], a[1])
            })?,
        )?,
    )?;
    p.set(
        c"loop",
        with_default(options.get(c"loop")?, ports.get(c"runToolLoop")?)?,
    )?;
    p.set(
        c"clock",
        with_default(options.get(c"now")?, p.global()?.get(c"Date")?.get(c"now")?)?,
    )?;
    p.set(
        c"maxTurns",
        with_default(options.get(c"maxTurns")?, num(p, 12.)?)?,
    )?;
    for key in [c"resolveTarget", c"probe"] {
        if !callable(p.get(key)?)? {
            return Err(p.type_error(&format!("{} required", key.to_str().unwrap())));
        }
    }
    p.set(c"runs", map(p)?)?;
    p.set(c"controllers", map(p)?)?;
    freeze(defaulted_methods(
        p,
        &[
            ("start", 0, 1, |p, a| start(p, a[0])),
            ("get", 1, 1, |p, a| {
                let runs = p.get(c"runs")?;
                if !has(runs, a[0])? {
                    return null(p);
                }
                let run = get(runs, a[0])?;
                fields(
                    p,
                    &[
                        ("id", run.get(c"id")?),
                        ("status", run.get(c"status")?),
                        ("startedAt", run.get(c"startedAt")?),
                        ("finishedAt", run.get(c"finishedAt")?),
                        ("steps", slice(run.get(c"steps")?, -60., None)?),
                        ("turns", run.get(c"turns")?),
                        ("report", run.get(c"report")?),
                        ("error", run.get(c"error")?),
                    ],
                )
            }),
            ("cancel", 1, 1, |p, a| {
                let c = get(p.get(c"controllers")?, a[0])?;
                if c.truthy()? {
                    call(c, c"abort", &[])?;
                }
                flag(p, c.truthy()?)
            }),
        ],
    )?)
}

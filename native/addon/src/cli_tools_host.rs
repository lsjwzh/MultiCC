//! CLI tools lifecycle and Promise composition. Core owns cache/job policy;
//! live Node ports supply module resolution, filesystem and process handles.
use crate::event_push_ports::util::*;
use napi_derive::napi;
use std::ffi::CStr;

fn port<'a>(p: L<'a>, key: &CStr) -> Result<L<'a>> {
    p.get(c"ports")?.get(key)
}
fn option<'a>(p: L<'a>, key: &CStr) -> Result<L<'a>> {
    p.get(c"options")?.get(key)
}
fn request<'a>(p: L<'a>, op: &str, input: L<'a>) -> Result<L<'a>> {
    call(p.get(c"state")?, c"request", &[text(p, op)?, input])
}
fn empty<'a>(p: L<'a>, op: &str) -> Result<L<'a>> {
    request(p, op, obj(p)?)
}
fn clock(p: L<'_>) -> Result<L<'_>> {
    p.get(c"clock")?.call_plain(&[])
}
fn at(p: L<'_>) -> Result<L<'_>> {
    iso(clock(p)?)
}
fn availability(p: L<'_>) -> Result<L<'_>> {
    or(
        call(p.get(c"options")?, c"cliAvailabilitySummary", &[])?,
        obj(p)?,
    )
}
fn pins(p: L<'_>) -> Result<L<'_>> {
    let out = obj(p)?;
    p.get(c"pinNames")?
        .for_each(|name| out.set_key(name, p.get(c"pinEnv")?.get_key(name)?))?;
    Ok(out)
}
fn real_path<'a>(p: L<'a>, cmd: L<'a>) -> Result<L<'a>> {
    Ok(p.catch(|| call(port(p, c"fs")?, c"realpathSync", &[cmd]))?
        .unwrap_or(cmd))
}
fn commands(p: L<'_>) -> Result<L<'_>> {
    let cmds = option(p, c"cliCommands")?;
    if cmds.truthy()? && object(cmds)? {
        return Ok(cmds);
    }
    Ok(p.catch(|| {
        call(
            port(p, c"binding")?.get(c"cliCommands")?,
            c"resolveCliCommands",
            &[fields(
                p,
                &[(
                    "logger",
                    methods(
                        p,
                        &[("log", 0, |p, _| undef(p)), ("warn", 0, |p, _| undef(p))],
                    )?,
                )],
            )?],
        )
    })?
    .unwrap_or(obj(p)?))
}
fn active(p: L<'_>) -> Result<L<'_>> {
    let out = array(p)?;
    let records = option(p, c"records")?;
    if !callable(records.get(c"values")?)? {
        return Ok(out);
    }
    call(records, c"values", &[])?.for_each(|session| {
        if !session.optional(c"cli")?.truthy()? || !session.optional(c"id")?.truthy()? {
            return Ok(());
        }
        p.catch(|| {
            if has(option(p, c"chatSessions")?, session.get(c"id")?)?
                || call(
                    p.get(c"options")?,
                    c"hasLiveBackgroundTasks",
                    &[session.get(c"id")?],
                )?
                .truthy()?
            {
                push(out, session.get(c"cli")?)?;
            }
            undef(p)
        })?;
        Ok(())
    })?;
    Ok(out)
}
fn send<'a>(res: L<'a>, result: L<'a>) -> Result<L<'a>> {
    let response = result.get(c"response")?;
    call(
        call(res, c"status", &[response.get(c"status")?])?,
        c"json",
        &[response.get(c"body")?],
    )
}
fn ignore<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    undef(p)
}
fn refresh<'a>(p: L<'a>, force: bool) -> Result<L<'a>> {
    async_result(p, || {
        if force {
            p.get(c"refresh")?
                .call_plain(&[fields(p, &[("force", flag(p, true)?)])?])
        } else {
            p.get(c"refresh")?.call_plain(&[])
        }
    })
}
fn probe<'a>(p: L<'a>, cmd: L<'a>) -> Result<L<'a>> {
    let ctx = fields(p, &[("p", p), ("cmd", cmd), ("settled", flag(p, false)?)])?;
    let executor = function(ctx, "", 2, 2, |ctx, a| {
        ctx.set(c"resolve", a[0])?;
        let done = function(ctx, "", 3, 3, |ctx, a| {
            let error = if a[0].truthy()? {
                string(or(a[0].get(c"message")?, a[0])?)?
            } else {
                null(ctx)?
            };
            probe_done(
                ctx,
                fields(ctx, &[("stdout", a[1]), ("stderr", a[2]), ("error", error)])?,
            )
        })?;
        let p = ctx.get(c"p")?;
        let result = p.get(c"execFile")?.call_plain(&[
            ctx.get(c"cmd")?,
            strings(p, &["--version"])?,
            fields(
                p,
                &[
                    ("timeout", port(p, c"versionTimeout")?),
                    ("maxBuffer", num(p, 65536.)?),
                    ("windowsHide", flag(p, true)?),
                ],
            )?,
            done,
        ]);
        if let Err(e) = result {
            let e = caught_value(p, e)?;
            probe_done(
                ctx,
                fields(p, &[("error", string(or(e.optional(c"message")?, e)?)?)])?,
            )?;
        }
        undef(p)
    })?;
    p.global()?.get(c"Promise")?.construct(&[executor])
}
fn probe_done<'a>(ctx: L<'a>, input: L<'a>) -> Result<L<'a>> {
    if !ctx.get(c"settled")?.truthy()? {
        ctx.set(c"settled", flag(ctx, true)?)?;
        ctx.get(c"resolve")?
            .call_plain(&[request(ctx.get(c"p")?, "probeVersion", input)?])?;
    }
    undef(ctx)
}
fn bundled<'a>(p: L<'a>, force: L<'a>) -> Result<L<'a>> {
    async_result(p, || {
        let override_ = option(p, c"bundledClaudeCodeVersion")?;
        if callable(override_)? {
            return call(p.get(c"options")?, c"bundledClaudeCodeVersion", &[]);
        }
        if !override_.undefined()? {
            return option(p, c"bundledClaudeCodeVersion");
        }
        let now = clock(p)?;
        let plan = request(
            p,
            "bundledPlan",
            fields(p, &[("now", now), ("force", force)])?,
        )?;
        if plan.get(c"cached")?.truthy()? {
            return plan.get(c"version");
        }
        let binary = call(port(p, c"capability")?, c"bundledClaudeCodeBinary", &[])?;
        let ctx = fields(p, &[("p", p), ("now", now)])?;
        let result = if binary.truthy()? {
            probe(p, binary)?
        } else {
            null(p)?
        };
        if !binary.truthy()? {
            return request(
                p,
                "bundledCommit",
                fields(p, &[("now", now), ("version", null(p)?)])?,
            );
        }
        then(result, ctx, |ctx, a| {
            request(
                ctx.get(c"p")?,
                "bundledCommit",
                fields(
                    ctx,
                    &[
                        ("now", ctx.get(c"now")?),
                        ("version", or(a[0].optional(c"version")?, null(ctx)?)?),
                    ],
                )?,
            )
        })
    })
}
fn latest<'a>(p: L<'a>, pkg: L<'a>) -> Result<L<'a>> {
    async_result(p, || {
        let opts = p.get(c"options")?;
        if callable(opts.get(c"fetchLatestVersionWithSource")?)? {
            return call(opts, c"fetchLatestVersionWithSource", &[pkg]);
        }
        if callable(opts.get(c"fetchLatestVersion")?)? {
            return then(call(opts, c"fetchLatestVersion", &[pkg])?, p, |p, a| {
                fields(
                    p,
                    &[
                        ("version", a[0]),
                        ("registry", or(option(p, c"registryBase")?, null(p)?)?),
                    ],
                )
            });
        }
        call(
            port(p, c"upstream")?,
            c"fetchLatestVersionWithSource",
            &[
                pkg,
                fields(p, &[("registryBase", opts.get(c"registryBase")?)])?,
            ],
        )
    })
}
fn collect<'a>(p: L<'a>, force: L<'a>) -> Result<L<'a>> {
    async_result(p, || {
        let ctx = fields(p, &[("p", p), ("force", force)])?;
        if force.truthy()? {
            then(recover(refresh(p, true)?, p, ignore)?, ctx, collect_local)
        } else {
            collect_local(ctx, &mut [])
        }
    })
}
fn collect_local<'a>(ctx: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let p = ctx.get(c"p")?;
    let now = clock(p)?;
    let force = ctx.get(c"force")?;
    let facts = fields(p, &[("now", now), ("force", force)])?;
    let local = request(p, "localPeek", facts)?;
    if local.truthy()? {
        ctx.set(c"local", local)?;
        return collect_baseline(ctx);
    }
    facts.set(c"commands", commands(p)?)?;
    facts.set(c"availability", availability(p)?)?;
    facts.set(c"bundledVersions", p.get(c"bundledVersions")?)?;
    let local = request(p, "localPlan", facts)?;
    ctx.set(c"localPlan", local)?;
    let results = array(p)?;
    ctx.set(c"results", results)?;
    let pending = array(p)?;
    local.get(c"probes")?.for_each(|item| {
        let owner = fields(p, &[("item", item), ("results", results)])?;
        push(
            pending,
            then(probe(p, item.get(c"cmd")?)?, owner, |o, a| {
                push(
                    o.get(c"results")?,
                    copy(o.get(c"item")?, &[("result", a[0])])?,
                )?;
                undef(o)
            })?,
        )
    })?;
    then(all(pending)?, ctx, |ctx, _| {
        let plan = ctx.get(c"localPlan")?;
        ctx.set(
            c"local",
            request(
                ctx.get(c"p")?,
                "localCommit",
                fields(
                    ctx,
                    &[
                        ("now", plan.get(c"at")?),
                        ("initial", plan.get(c"initial")?),
                        ("results", ctx.get(c"results")?),
                    ],
                )?,
            )?,
        )?;
        collect_baseline(ctx)
    })
}
fn collect_baseline(ctx: L<'_>) -> Result<L<'_>> {
    let p = ctx.get(c"p")?;
    then(bundled(p, ctx.get(c"force")?)?, ctx, |ctx, a| {
        let p = ctx.get(c"p")?;
        ctx.set(c"baseline", a[0])?;
        let plan = request(
            p,
            "latestPlan",
            fields(
                p,
                &[
                    ("now", clock(p)?),
                    ("force", ctx.get(c"force")?),
                    ("versions", ctx.get(c"local")?.get(c"versions")?),
                    ("baseline", a[0]),
                ],
            )?,
        )?;
        ctx.set(c"upstream", plan)?;
        if plan.get(c"cached")?.truthy()? {
            return collect_finish(ctx);
        }
        let results = array(p)?;
        ctx.set(c"latestResults", results)?;
        let pending = array(p)?;
        plan.get(c"probes")?.for_each(|item| {
            let owner = fields(p, &[("item", item), ("results", results)])?;
            let fetch = recover(latest(p, item.get(c"pkg")?)?, p, |p, _| null(p))?;
            push(
                pending,
                then(fetch, owner, |o, a| {
                    push(
                        o.get(c"results")?,
                        fields(
                            o,
                            &[
                                ("family", o.get(c"item")?.get(c"family")?),
                                ("result", a[0]),
                            ],
                        )?,
                    )?;
                    undef(o)
                })?,
            )
        })?;
        then(all(pending)?, ctx, |ctx, _| {
            let plan = ctx.get(c"upstream")?;
            ctx.set(
                c"upstream",
                request(
                    ctx.get(c"p")?,
                    "latestCommit",
                    fields(
                        ctx,
                        &[
                            ("now", plan.get(c"at")?),
                            ("initial", plan.get(c"initial")?),
                            ("registry", plan.get(c"registry")?),
                            ("results", ctx.get(c"latestResults")?),
                        ],
                    )?,
                )?,
            )?;
            collect_finish(ctx)
        })
    })
}
fn collect_finish(ctx: L<'_>) -> Result<L<'_>> {
    let p = ctx.get(c"p")?;
    let pins = pins(p)?;
    let paths = obj(p)?;
    values(pins)?.for_each(|v| {
        if v.truthy()? {
            let key = call(string(v)?, c"trim", &[])?;
            let value = call(string(v)?, c"trim", &[])?;
            paths.set_key(key, real_path(p, value)?)?;
        }
        Ok(())
    })?;
    request(
        p,
        "versions",
        fields(
            p,
            &[
                ("local", ctx.get(c"local")?),
                ("upstream", ctx.get(c"upstream")?),
                ("baseline", ctx.get(c"baseline")?),
                ("active", active(p)?),
                ("pins", pins),
                ("realPaths", paths),
                ("sep", port(p, c"path")?.get(c"sep")?),
            ],
        )?,
    )
}

fn event<'a>(ctx: L<'a>, kind: &str, facts: L<'a>) -> Result<L<'a>> {
    let p = ctx.get(c"p")?;
    request(
        p,
        "jobEvent",
        merged(
            p,
            &[
                fields(
                    p,
                    &[
                        ("id", ctx.get(c"job")?.get(c"id")?),
                        ("kind", text(p, kind)?),
                        ("at", at(p)?),
                    ],
                )?,
                facts,
            ],
        )?,
    )
}
fn clear_timer(ctx: L<'_>) -> Result<()> {
    let timer = ctx.get(c"timer")?;
    if timer.truthy()? {
        ctx.global()?.get(c"clearTimeout")?.call_plain(&[timer])?;
        ctx.set(c"timer", null(ctx)?)?;
    }
    Ok(())
}
fn unref(timer: L<'_>) -> Result<()> {
    let cb = timer.optional(c"unref")?;
    if !cb.nullish()? {
        cb.call(timer, &[])?;
    }
    Ok(())
}
fn launch<'a>(p: L<'a>, cli: L<'a>) -> Result<L<'a>> {
    async_result(p, || {
        let process = port(p, c"process")?;
        let environment = request(
            p,
            "installEnvironment",
            fields(
                p,
                &[
                    ("cli", cli),
                    ("path", process.get(c"env")?.get(c"PATH")?),
                    (
                        "localBin",
                        call(
                            port(p, c"path")?,
                            c"join",
                            &[
                                call(port(p, c"os")?, c"homedir", &[])?,
                                text(p, ".local/bin")?,
                            ],
                        )?,
                    ),
                ],
            )?,
        )?;
        let env = merged(p, &[process.get(c"env")?, environment.get(c"patch")?])?;
        let cmd = commands(p)?.get_key(cli)?;
        let native = request(
            p,
            "nativeUpgrade",
            fields(
                p,
                &[
                    ("cmd", cmd),
                    ("real", real_path(p, cmd)?),
                    ("target", environment.get(c"target")?),
                    ("sep", port(p, c"path")?.get(c"sep")?),
                ],
            )?,
        )?;
        let spec = p
            .get(c"installSpecs")?
            .get_key(environment.get(c"target")?)?;
        let needs_brew = request(
            p,
            "needsBrewProbe",
            fields(
                p,
                &[
                    ("nativeUpgrade", native),
                    ("command", spec.get(c"command")?),
                ],
            )?,
        )?;
        let owner = if needs_brew.truthy()? {
            p.catch(|| {
                p.get(c"brewOwnerOf")?.call_plain(&[
                    commands(p)?.get_key(cli)?,
                    fields(p, &[("envPath", env.get(c"PATH")?)])?,
                ])
            })?
            .unwrap_or(null(p)?)
        } else {
            null(p)?
        };
        let random = call(
            call(port(p, c"crypto")?, c"randomBytes", &[num(p, 8.)?])?,
            c"toString",
            &[text(p, "hex")?],
        )?;
        let job = request(
            p,
            "launch",
            fields(
                p,
                &[
                    ("cli", cli),
                    ("id", cat(p, &[text(p, "cli-install_")?, random])?),
                    ("at", at(p)?),
                    ("nativeUpgrade", native),
                    ("brewOwner", owner),
                ],
            )?,
        )?;
        let ctx = fields(p, &[("p", p), ("job", job)])?;
        // The Rust mutex is registered synchronously, before proxy discovery.
        let proxy = async_result(p, || {
            or(
                option(p, c"getChildProxyEnv")?,
                port(p, c"binding")?
                    .get(c"outbound")?
                    .get(c"getChildProxyEnv")?,
            )?
            .call_plain(&[env])
        })?;
        call(
            resolved(proxy)?,
            c"then",
            &[
                function(ctx, "", 1, 1, |ctx, a| {
                    let p = ctx.get(c"p")?;
                    let result = p.get(c"spawn")?.call_plain(&[
                        text(p, "bash")?,
                        array_of(p, &[text(p, "-c")?, ctx.get(c"job")?.get(c"command")?])?,
                        fields(p, &[("windowsHide", flag(p, true)?), ("env", a[0])])?,
                    ]);
                    let proc = match result {
                        Ok(proc) => proc,
                        Err(error) => {
                            return spawn_error(ctx, caught_value(p, error)?);
                        }
                    };
                    // Listener registration shares the spawn continuation. Errors
                    // here reject launch, rather than becoming a spawn failure.
                    wire_process(ctx, proc)?;
                    ctx.get(c"job")
                })?,
                function(ctx, "", 1, 1, |ctx, a| spawn_error(ctx, a[0]))?,
            ],
        )
    })
}

fn spawn_error<'a>(ctx: L<'a>, error: L<'a>) -> Result<L<'a>> {
    event(
        ctx,
        "spawnError",
        fields(
            ctx,
            &[("error", string(or(error.optional(c"message")?, error)?)?)],
        )?,
    )?;
    ctx.get(c"job")
}
fn wire_process<'a>(ctx: L<'a>, proc: L<'a>) -> Result<()> {
    ctx.set(c"proc", proc)?;
    let timer = ctx.global()?.get(c"setTimeout")?.call_plain(&[
        function(ctx, "", 0, 0, |ctx, _| {
            if event(ctx, "timeout", obj(ctx)?)?.get(c"kill")?.truthy()? {
                ctx.catch(|| call(ctx.get(c"proc")?, c"kill", &[text(ctx, "SIGKILL")?]))?;
            }
            undef(ctx)
        })?,
        ctx.get(c"job")?.get(c"timeoutMs")?,
    ])?;
    ctx.set(c"timer", timer)?;
    unref(timer)?;
    let streams = [proc.get(c"stdout")?, proc.get(c"stderr")?];
    for stream in streams {
        let on = stream.optional(c"on")?;
        if !on.nullish()? {
            on.call(
                stream,
                &[
                    text(ctx, "data")?,
                    function(ctx, "", 1, 1, |ctx, a| {
                        request(
                            ctx.get(c"p")?,
                            "jobLog",
                            fields(
                                ctx,
                                &[
                                    ("id", ctx.get(c"job")?.get(c"id")?),
                                    ("text", string(a[0])?),
                                ],
                            )?,
                        )
                    })?,
                ],
            )?;
        }
    }
    call(
        proc,
        c"on",
        &[
            text(ctx, "error")?,
            function(ctx, "", 1, 1, |ctx, a| {
                if event(
                    ctx,
                    "error",
                    fields(
                        ctx,
                        &[("error", string(or(a[0].optional(c"message")?, a[0])?)?)],
                    )?,
                )?
                .get(c"accepted")?
                .truthy()?
                {
                    clear_timer(ctx)?;
                }
                undef(ctx)
            })?,
        ],
    )?;
    call(
        proc,
        c"on",
        &[
            text(ctx, "exit")?,
            function(ctx, "", 2, 2, |ctx, a| {
                async_result(ctx, || {
                    let result = event(
                        ctx,
                        "exit",
                        fields(ctx, &[("code", a[0]), ("signal", a[1])])?,
                    )?;
                    if !result.get(c"accepted")?.truthy()? {
                        return undef(ctx);
                    }
                    clear_timer(ctx)?;
                    if !result.get(c"refresh")?.truthy()? {
                        return undef(ctx);
                    }
                    let p = ctx.get(c"p")?;
                    then(recover(refresh(p, true)?, p, ignore)?, ctx, |ctx, _| {
                        let p = ctx.get(c"p")?;
                        let next = request(
                            p,
                            "jobRefresh",
                            fields(
                                p,
                                &[
                                    ("id", ctx.get(c"job")?.get(c"id")?),
                                    ("availability", availability(p)?),
                                ],
                            )?,
                        )?;
                        if next.optional(c"verify")?.truthy()? {
                            let verify = fields(
                                ctx,
                                &[("p", p), ("job", ctx.get(c"job")?), ("next", next)],
                            )?;
                            let promise = then(undef(p)?, verify, |ctx, _| {
                                let p = ctx.get(c"p")?;
                                let cmd = commands(p)?.get_key(ctx.get(c"next")?.get(c"cli")?)?;
                                if !cmd.truthy()? {
                                    return undef(p);
                                }
                                ctx.set(c"cmd", cmd)?;
                                then(probe(p, cmd)?, ctx, |ctx, a| {
                                    let p = ctx.get(c"p")?;
                                    request(
                                        p,
                                        "jobVerify",
                                        fields(
                                            p,
                                            &[
                                                ("id", ctx.get(c"job")?.get(c"id")?),
                                                ("cmd", ctx.get(c"cmd")?),
                                                ("version", a[0].get(c"version")?),
                                                ("pins", pins(p)?),
                                            ],
                                        )?,
                                    )?;
                                    undef(p)
                                })
                            })?;
                            recover(promise, p, ignore)?;
                        }
                        undef(p)
                    })
                })
            })?,
        ],
    )?;
    Ok(())
}
fn unpin<'a>(p: L<'a>, req: L<'a>, res: L<'a>) -> Result<L<'a>> {
    let requested = or(req.get(c"params")?.optional(c"cli")?, text(p, "")?)?;
    let validation = request(p, "unpinValidate", fields(p, &[("requested", requested)])?)?;
    if validation.get(c"response")?.truthy()? {
        return send(res, validation);
    }
    let pin = obj(p)?;
    pin.set_key(
        validation.get(c"name")?,
        p.get(c"pinEnv")?.get_key(validation.get(c"name")?)?,
    )?;
    let plan = request(
        p,
        "unpinStart",
        fields(p, &[("requested", requested), ("pins", pin)])?,
    )?;
    if plan.get(c"response")?.truthy()? {
        return send(res, plan);
    }
    let fs = port(p, c"fs")?;
    let file = p.get(c"envFile")?;
    let content = p
        .catch(|| call(fs, c"readFileSync", &[file, text(p, "utf8")?]))?
        .unwrap_or(null(p)?);
    let rewrite = request(
        p,
        "unpinText",
        copy(plan, &[("text", content), ("at", at(p)?)])?,
    )?;
    if rewrite.get(c"response")?.truthy()? {
        return send(res, rewrite);
    }
    let tmp = cat(
        p,
        &[file, text(p, ".tmp-")?, port(p, c"process")?.get(c"pid")?],
    )?;
    let success = p
        .catch(|| {
            call(fs, c"writeFileSync", &[tmp, rewrite.get(c"text")?])?;
            call(fs, c"renameSync", &[tmp, file])?;
            flag(p, true)
        })?
        .is_some();
    if !success {
        p.catch(|| call(fs, c"unlinkSync", &[tmp]))?;
    } else {
        let deleted = call(
            p.global()?.get(c"Reflect")?,
            c"deleteProperty",
            &[p.get(c"pinEnv")?, plan.get(c"name")?],
        )?;
        if !deleted.truthy()? {
            return Err(p.type_error("Cannot delete pinned environment property"));
        }
    }
    send(
        res,
        request(
            p,
            "unpinResult",
            copy(plan, &[("success", flag(p, success)?)])?,
        )?,
    )
}
fn route<'a>(ctx: L<'a>, req: L<'a>, res: L<'a>) -> Result<L<'a>> {
    let p = ctx.get(c"p")?;
    match s(ctx.get(c"kind")?)?.as_str() {
        "specs" => then(
            refresh(p, false)?,
            fields(p, &[("p", p), ("res", res)])?,
            |ctx, _| {
                let p = ctx.get(c"p")?;
                send(
                    ctx.get(c"res")?,
                    request(
                        p,
                        "specs",
                        fields(p, &[("availability", availability(p)?)])?,
                    )?,
                )
            },
        ),
        "status" => {
            let id = string(or(req.get(c"params")?.optional(c"jobId")?, text(p, "")?)?)?;
            let lookup = request(
                p,
                "jobStatus",
                fields(p, &[("id", id), ("lookupOnly", flag(p, true)?)])?,
            )?;
            if lookup.get(c"response")?.truthy()? {
                return send(res, lookup);
            }
            send(
                res,
                request(
                    p,
                    "jobStatus",
                    fields(p, &[("id", id), ("availability", availability(p)?)])?,
                )?,
            )
        }
        "versions" => {
            let force = request(p, "force", fields(p, &[("query", req.get(c"query")?)])?)?;
            then(collect(p, force)?, res, |res, a| send(res, a[0]))
        }
        "unpin" => unpin(p, req, res),
        _ => {
            let kind = ctx.get(c"kind")?;
            let requested = or(req.get(c"params")?.optional(c"cli")?, text(p, "")?)?;
            let validation = request(
                p,
                "installValidate",
                fields(p, &[("kind", kind), ("requested", requested)])?,
            )?;
            if validation.get(c"response")?.truthy()? {
                return send(res, validation);
            }
            let available = if validation.get(c"needAvailability")?.truthy()? {
                availability(p)?
            } else {
                null(p)?
            };
            let plan = request(
                p,
                "installPlan",
                fields(
                    p,
                    &[
                        ("kind", kind),
                        ("requested", requested),
                        ("availability", available),
                    ],
                )?,
            )?;
            if plan.get(c"response")?.truthy()? {
                return send(res, plan);
            }
            let owner = fields(p, &[("p", p), ("res", res), ("kind", kind), ("plan", plan)])?;
            then(launch(p, plan.get(c"cli")?)?, owner, |ctx, a| {
                let p = ctx.get(c"p")?;
                let lanes = if ctx.get(c"plan")?.get(c"needActive")?.truthy()? {
                    active(p)?
                } else {
                    array(p)?
                };
                send(
                    ctx.get(c"res")?,
                    request(
                        p,
                        "installResponse",
                        fields(
                            p,
                            &[
                                ("id", a[0].get(c"id")?),
                                ("kind", ctx.get(c"kind")?),
                                ("active", lanes),
                            ],
                        )?,
                    )?,
                )
            })
        }
    }
}
fn watch(p: L<'_>) -> Result<L<'_>> {
    let plan = empty(p, "watchStart")?;
    if plan.get(c"start")?.truthy()? {
        let run = function(p, "", 0, 0, |p, _| {
            let pending = then(undef(p)?, p, |p, _| collect(p, flag(p, true)?))?;
            recover(pending, p, |p, a| {
                let logger = or(option(p, c"logger")?, p.global()?.get(c"console")?)?;
                let warn = logger.get(c"warn")?;
                if !warn.nullish()? {
                    let message = a[0].optional(c"message")?;
                    let message = if message.truthy()? {
                        message
                    } else {
                        string(a[0])?
                    };
                    warn.call(
                        logger,
                        &[cat(
                            p,
                            &[text(p, "[multicc] CLI update check failed: ")?, message],
                        )?],
                    )?;
                }
                undef(p)
            })
        })?;
        unref(
            p.global()?
                .get(c"setTimeout")?
                .call_plain(&[run, plan.get(c"startupMs")?])?,
        )?;
        unref(
            p.global()?
                .get(c"setInterval")?
                .call_plain(&[run, plan.get(c"intervalMs")?])?,
        )?;
    }
    flag(p, true)
}
fn create<'a>(ports: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let clock = or(
        options.get(c"clock")?,
        ports.global()?.get(c"Date")?.get(c"now")?,
    )?;
    let capability = ports.get(c"capability")?;
    let native = ports.get(c"addon")?;
    let specs = or(options.get(c"installSpecs")?, ports.get(c"officialSpecs")?)?;
    let supported = options.get(c"supportedClis")?;
    let packages = call(capability, c"npmPackages", &[])?;
    let catalog = array(ports)?;
    options.get(c"supportedClis")?.for_each(|id| {
        push(
            catalog,
            fields(
                ports,
                &[
                    ("id", id),
                    ("canonical", call(capability, c"nameOf", &[id])?),
                    ("family", call(capability, c"familyOf", &[id])?),
                    ("familyName", call(capability, c"familyNameOf", &[id])?),
                    ("bundled", call(capability, c"isBundled", &[id])?),
                    (
                        "terminal",
                        call(capability, c"offersIn", &[id, text(ports, "terminal")?])?,
                    ),
                    ("engines", call(capability, c"bundledEnginesOf", &[id])?),
                ],
            )?,
        )
    })?;
    let state = native.get(c"RustCliToolsRuntime")?.construct(&[fields(
        ports,
        &[
            ("specs", specs),
            ("supported", supported),
            ("npmPackages", packages),
            ("catalog", catalog),
        ],
    )?])?;
    let p = fields(
        ports,
        &[
            ("ports", ports),
            ("options", options),
            ("state", state),
            ("installSpecs", specs),
            ("clock", clock),
            (
                "pinEnv",
                or(options.get(c"env")?, ports.get(c"process")?.get(c"env")?)?,
            ),
            (
                "envFile",
                or(options.get(c"envFile")?, ports.get(c"envFile")?)?,
            ),
            (
                "refresh",
                or(
                    options.get(c"refreshCliEnvironment")?,
                    ports.get(c"binding")?.get(c"windowsEnv")?.get(c"refresh")?,
                )?,
            ),
            (
                "spawn",
                or(
                    options.get(c"spawnProcess")?,
                    ports.get(c"childProcess")?.get(c"spawn")?,
                )?,
            ),
            (
                "execFile",
                or(
                    options.get(c"execFileVersion")?,
                    ports.get(c"childProcess")?.get(c"execFile")?,
                )?,
            ),
            (
                "brewOwnerOf",
                or(
                    options.get(c"homebrewOwnerOf")?,
                    ports.get(c"homebrew")?.get(c"homebrewOwnerOf")?,
                )?,
            ),
        ],
    )?;
    p.set(c"pinNames", empty(p, "pinNames")?)?;
    let installed = p
        .catch(|| {
            let binary = call(capability, c"bundledClaudeCodeBinary", &[])?;
            if !binary.truthy()? {
                return undef(p);
            }
            let path = port(p, c"path")?;
            let file = call(
                path,
                c"join",
                &[call(path, c"dirname", &[binary])?, text(p, "package.json")?],
            )?;
            read_json(p, file)?.get(c"version")
        })?
        .unwrap_or(undef(p)?);
    let declared = p
        .catch(|| call(ports, c"declaredEngine", &[]))?
        .unwrap_or(undef(p)?);
    p.set(
        c"bundledVersions",
        fields(
            p,
            &[(
                "claude",
                request(
                    p,
                    "bundledEngineVersion",
                    fields(p, &[("installed", installed), ("declared", declared)])?,
                )?,
            )],
        )?,
    )?;
    methods(
        p,
        &[
            ("mountRoutes", 2, |p, a| {
                for (verb, path, kind) in [
                    (c"get", "/api/cli/install-specs", "specs"),
                    (c"post", "/api/cli/:cli/install", "install"),
                    (c"post", "/api/cli/:cli/upgrade", "upgrade"),
                    (c"get", "/api/cli/install-status/:jobId", "status"),
                    (c"get", "/api/cli/versions", "versions"),
                    (c"post", "/api/cli/:cli/unpin", "unpin"),
                ] {
                    let ctx = fields(p, &[("p", p), ("kind", text(p, kind)?)])?;
                    let handler = function(ctx, "", 2, 2, |ctx, a| {
                        async_result(ctx, || route(ctx, a[0], a[1]))
                    })?;
                    call(a[0], verb, &[text(p, path)?, a[1].call_plain(&[handler])?])?;
                }
                undef(p)
            }),
            ("startUpdateWatch", 0, |p, _| watch(p)),
        ],
    )?
    .freeze()
}
fn npm<'a>(ports: L<'a>, command: L<'a>) -> Result<L<'a>> {
    call(
        ports.get(c"addon")?,
        c"homebrewTakeoverRequest",
        &[
            text(ports, "npmGlobal")?,
            fields(
                ports,
                &[("command", string(or(command, text(ports, "")?)?)?)],
            )?,
        ],
    )
}
#[napi]
pub fn cli_tools_host_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let ports = L::new(&env, ports);
    let homebrew = defaulted_methods(
        ports,
        &[
            ("homebrewOwnerOf", 1, 2, |p, a| {
                let opts = default_object(a[1])?;
                let native = p.get(c"addon")?;
                call(
                    native,
                    c"homebrewResolveOwner",
                    &[
                        a[0],
                        with_default(
                            opts.get(c"envPath")?,
                            p.get(c"process")?.get(c"env")?.get(c"PATH")?,
                        )?,
                        with_default(opts.get(c"realpath")?, p.get(c"fs")?.get(c"realpathSync")?)?,
                        p.get(c"path")?,
                        p.get(c"fs")?.get(c"existsSync")?,
                        native,
                    ],
                )
            }),
            ("isNpmGlobalInstall", 1, 1, |p, a| npm(p, a[0])),
            ("takeoverCommand", 2, 2, |p, a| {
                if !a[0].truthy()? || !npm(p, a[1])?.truthy()? {
                    return Ok(a[1]);
                }
                let result = call(
                    p.get(c"addon")?,
                    c"homebrewTakeoverRequest",
                    &[
                        text(p, "takeover")?,
                        fields(
                            p,
                            &[
                                ("owner", pick(a[0], &[c"kind", c"name"])?),
                                ("command", string(a[1])?),
                            ],
                        )?,
                    ],
                )?;
                if result.nullish()? {
                    Ok(a[1])
                } else {
                    Ok(result)
                }
            }),
        ],
    )?;
    ports.set(c"homebrew", homebrew)?;
    let specs = call(
        ports.get(c"addon")?,
        c"cliToolsOfficialSpecs",
        &[call(ports.get(c"capability")?, c"updateSpecs", &[])?],
    )?;
    values(specs)?.for_each(|spec| {
        spec.freeze()?;
        Ok(())
    })?;
    specs.freeze()?;
    ports.set(c"officialSpecs", specs)?;
    let api = methods(ports, &[("createCliToolsHost", 1, |p, a| create(p, a[0]))])?;
    api.set(c"homebrewTakeover", homebrew)?;
    api.set(c"OFFICIAL_INSTALL_SPECS", specs)?;
    Ok(api.raw())
}

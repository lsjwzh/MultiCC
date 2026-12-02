use super::*;

fn exec<'a>(p: L<'a>, command: L<'a>, args: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let job = fields(
        p,
        &[
            ("exec", p.get(c"exec")?),
            ("command", command),
            ("args", args),
            ("options", options),
        ],
    )?;
    promise(job, |job, a| {
        let receive = function(a[0], "", 3, 3, |done, a| {
            apply(
                done,
                &[fields(
                    done,
                    &[("err", a[0]), ("stdout", a[1]), ("stderr", a[2])],
                )?],
            )
        })?;
        apply(
            job.get(c"exec")?,
            &[
                job.get(c"command")?,
                job.get(c"args")?,
                job.get(c"options")?,
                receive,
            ],
        )?;
        undef(job)
    })
}

fn timeout<'a>(p: L<'a>, time: L<'a>) -> Result<L<'a>> {
    fields(p, &[("timeout", time)])
}

fn exec_file(p: L<'_>) -> Result<L<'_>> {
    require(p, "node:child_process")?.get(c"execFile")
}

fn is_macos<'a>(p: L<'a>, options: L<'a>) -> Result<L<'a>> {
    flag(
        p,
        option(options, c"platform", || process(p)?.get(c"platform"))?.is_string("darwin")?,
    )
}

pub(in super::super) fn unlock_password<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let options = default_object(a[0])?;
    let available = is_macos(p, options)?;
    let execute = option(options, c"execFileFn", || exec_file(p))?;
    let account = option(options, c"account", || {
        let value = env_var(p, c"USER")?;
        if value.truthy()? {
            Ok(value)
        } else {
            or(
                call(require(p, "node:os")?, c"userInfo", &[])?.get(c"username")?,
                text(p, "root")?,
            )
        }
    })?;
    let app = option(options, c"agentAppPath", || {
        or(
            env_var(p, c"MULTICC_AGENT_APP")?,
            text(p, "/Applications/MultiCC Agent.app")?,
        )
    })?;
    let ctx = state(
        p,
        &[
            ("available", available),
            ("exec", execute),
            ("account", account),
            ("app", app),
        ],
    )?;
    let out = fields(
        p,
        &[(
            "isAvailable",
            function(available, "isAvailable", 0, 0, constant)?,
        )],
    )?;
    for (name, operation, count) in [
        (c"hasPassword", "find", 0),
        (c"setPassword", "set", 1),
        (c"clearPassword", "clear", 0),
    ] {
        let method = name.to_str().expect("static method name");
        out.set(
            name,
            function(ctx, method, count, count, move |ctx, args| {
                async_result(ctx, || {
                    keychain(ctx, operation, args.first().copied().unwrap_or(undef(ctx)?))
                })
            })?,
        )?;
    }
    Ok(out)
}

fn keychain<'a>(p: L<'a>, operation: &'static str, password: L<'a>) -> Result<L<'a>> {
    let available = p.get(c"available")?;
    if !available.truthy()? && operation != "set" {
        return if operation == "find" {
            flag(p, false)
        } else {
            undef(p)
        };
    }
    let size = if password.kind()? == sys::ValueType::napi_string {
        password.get(c"length")?
    } else {
        num(p, 0.)?
    };
    let addon = native(p)?;
    let operation = text(p, operation)?;
    let args = call(
        addon,
        c"unlockKeychainPlan",
        &[
            operation,
            available,
            p.get(c"account")?,
            p.get(c"app")?,
            password,
            size,
        ],
    )?;
    let job = exec(
        p,
        text(p, "/usr/bin/security")?,
        args,
        timeout(p, num(p, 8000.)?)?,
    )?;
    let result = fields(p, &[("addon", addon), ("operation", operation)])?;
    then(job, result, |p, a| {
        let addon = p.get(c"addon")?;
        let operation = p.get(c"operation")?;
        let error = a[0].get(c"err")?;
        let ok = flag(p, !error.truthy()?)?;
        let missing = flag(p, error.optional(c"code")?.is_number(44.)?)?;
        let message = call(addon, c"unlockKeychainError", &[operation, ok, missing])?;
        if message.truthy()? {
            return Err(p
                .global()?
                .get(c"Error")?
                .construct(&[message])?
                .throw_error());
        }
        if operation.is_string("find")? {
            Ok(ok)
        } else {
            undef(p)
        }
    })
}

pub(in super::super) fn unlock_probe<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let options = default_object(a[0])?;
    let available = is_macos(p, options)?;
    let execute = option(options, c"execFileFn", || exec_file(p))?;
    let agent = option(options, c"agentBin", || {
        let configured = env_var(p, c"MULTICC_AGENT_BIN")?;
        if configured.truthy()? {
            Ok(configured)
        } else {
            join_path(
                p,
                &[
                    home(p)?,
                    text(p, ".multicc")?,
                    text(p, "bin")?,
                    text(p, "multicc-agent")?,
                ],
            )
        }
    })?;
    let ctx = state(
        p,
        &[
            ("available", available),
            ("exec", execute),
            ("agent", agent),
        ],
    )?;
    let desktop = function(ctx, "desktopPermissions", 0, 0, |ctx, _| {
        async_result(ctx, || desktop_permissions(ctx))
    })?;
    let ping = function(ctx, "runtimeReady", 0, 0, |ctx, _| {
        async_result(ctx, || {
            if !ctx.get(c"available")?.truthy()? {
                return flag(ctx, false);
            }
            let job = probe_agent(ctx, "ping", flag(ctx, false)?)?;
            then(job, ctx, |ctx, a| {
                let ready = ctx
                    .catch(|| {
                        Ok(!a[0].get(c"err")?.truthy()?
                            && parse(string(a[0].get(c"stdout")?)?)?
                                .get(c"powerProtocol")?
                                .is_number(1.)?)
                    })?
                    .unwrap_or(false);
                flag(ctx, ready)
            })
        })
    })?;
    let probe = function(ctx, "probe", 0, 1, |ctx, a| {
        async_result(ctx, || {
            let options = default_object(a[0])?;
            let ui = option(options, c"allowUI", || flag(ctx, false))?;
            if !ctx.get(c"available")?.truthy()? {
                return mac_unavailable(ctx);
            }
            let request = state(ctx, &[("ctx", ctx), ("ui", ui)])?;
            then(desktop_permissions(ctx)?, request, |p, a| {
                if !a[0].get(c"state")?.is_string("authorized")? {
                    return Ok(a[0]);
                }
                let ctx = p.get(c"ctx")?;
                then(probe_agent(ctx, "probe", p.get(c"ui")?)?, ctx, |ctx, a| {
                    let data = ctx
                        .catch(|| {
                            let output = string(or(a[0].get(c"stdout")?, text(ctx, "")?)?)?;
                            parse(call(output, c"trim", &[])?)
                        })?
                        .unwrap_or(null(ctx)?);
                    call(
                        native(ctx)?,
                        c"unlockProbeReply",
                        &[data, a[0].get(c"err")?],
                    )
                })
            })
        })
    })?;
    fields(
        p,
        &[
            (
                "isAvailable",
                function(available, "isAvailable", 0, 0, constant)?,
            ),
            ("probe", probe),
            ("runtimeReady", ping),
            ("desktopPermissions", desktop),
        ],
    )
}

fn mac_unavailable(p: L<'_>) -> Result<L<'_>> {
    fields(
        p,
        &[
            ("state", text(p, "unavailable")?),
            ("detail", text(p, "not-macos")?),
        ],
    )
}

fn probe_agent<'a>(p: L<'a>, method: &str, ui: L<'a>) -> Result<L<'a>> {
    let plan = call(native(p)?, c"unlockProbeCommand", &[text(p, method)?, ui])?;
    exec(
        p,
        p.get(c"agent")?,
        plan.get(c"args")?,
        timeout(p, plan.get(c"timeout")?)?,
    )
}

fn desktop_permissions(p: L<'_>) -> Result<L<'_>> {
    if !p.get(c"available")?.truthy()? {
        return mac_unavailable(p);
    }
    then(probe_agent(p, "status", flag(p, false)?)?, p, |p, a| {
        let reply = p
            .catch(|| parse(string(a[0].get(c"stdout")?)?))?
            .unwrap_or(undef(p)?);
        call(
            native(p)?,
            c"unlockDesktopReply",
            &[reply, a[0].get(c"err")?],
        )
    })
}

pub(in super::super) fn ark_quota<'a>(p: L<'a>) -> Result<L<'a>> {
    let env = process(p)?.get(c"env")?;
    let find = function(p, "find", 1, 1, |p, a| {
        let path = require(p, "node:path")?;
        let fs = require(p, "node:fs")?;
        let mode = fs.get(c"constants")?.get(c"X_OK")?;
        let paths = or(env_var(p, c"PATH")?, text(p, "")?)?;
        let paths = call(paths, c"split", &[path.get(c"delimiter")?])?;
        for index in 0..length(paths)? {
            let dir = paths.element(index)?;
            if dir.truthy()? {
                let file = call(path, c"join", &[dir, a[0]])?;
                if p.catch(|| call(fs, c"accessSync", &[file, mode]))?
                    .is_some()
                {
                    return Ok(file);
                }
            }
        }
        null(p)
    })?;
    let owner = call(
        native(p)?,
        c"arkCliOwner",
        &[fields(p, &[("env", env), ("find", find)])?],
    )?;
    let ctx = state(p, &[("owner", owner), ("exec", exec_file(p)?)])?;
    let fetch = function(ctx, "fetchArkUsage", 0, 1, |p, a| {
        async_result(p, || {
            let at = if a[0].undefined()? {
                date_now(p)?
            } else {
                a[0]
            };
            let owner = p.get(c"owner")?;
            let plan = call(owner, c"usagePlan", &[])?;
            let job = if plan.truthy()? {
                ark_run(p, plan)?
            } else {
                fields(
                    p,
                    &[
                        ("err", fields(p, &[("code", text(p, "ENOENT")?)])?),
                        ("stdout", text(p, "")?),
                        ("stderr", text(p, "")?),
                    ],
                )?
            };
            let result = fields(p, &[("owner", owner), ("at", at)])?;
            then(job, result, |p, a| {
                call(p.get(c"owner")?, c"result", &[a[0], p.get(c"at")?])
            })
        })
    })?;
    let install = function(ctx, "installArkcli", 0, 0, |p, _| {
        async_result(p, || {
            let owner = p.get(c"owner")?;
            let plan = call(owner, c"installation", &[])?;
            if !plan.get(c"cmd")?.truthy()? {
                return Ok(plan);
            }
            then(ark_run(p, plan)?, owner, |owner, a| {
                call(owner, c"installed", a)
            })
        })
    })?;
    let parse = function(p, "parseArkcliJsonStream", 1, 1, |p, a| {
        call(
            native(p)?,
            c"arkcliJson",
            &[string(or(a[0], text(p, "")?)?)?],
        )
    })?;
    fields(
        p,
        &[
            ("resolveArkcliBin", owner.get(c"resolveArkcliBin")?),
            ("fetchArkUsage", fetch),
            ("installArkcli", install),
            ("parseArkcliJsonStream", parse),
        ],
    )
}

fn ark_run<'a>(p: L<'a>, plan: L<'a>) -> Result<L<'a>> {
    let job = exec(
        p,
        plan.get(c"cmd")?,
        plan.get(c"args")?,
        plan.get(c"options")?,
    )?;
    then(job, p, |p, a| {
        fields(
            p,
            &[
                ("err", a[0].get(c"err")?),
                ("stdout", or(a[0].get(c"stdout")?, text(p, "")?)?),
                ("stderr", or(a[0].get(c"stderr")?, text(p, "")?)?),
            ],
        )
    })
}

pub(in super::super) fn find_sakura<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let options = default_object(a[0])?;
    let platform = option(options, c"platform", || process(p)?.get(c"platform"))?;
    let home_dir = option(options, c"home", || home(p))?;
    let exists = option(options, c"exists", || {
        require(p, "node:fs")?.get(c"existsSync")
    })?;
    if !platform.is_string("darwin")? {
        return null(p);
    }
    let paths = array_of(
        p,
        &[
            text(p, "/Applications/SakuraLauncher.app")?,
            join_path(p, &[home_dir, text(p, "Applications/SakuraLauncher.app")?])?,
        ],
    )?;
    call(
        native(p)?,
        c"sakuraFindApp",
        &[paths, require(p, "node:path")?.get(c"join")?, exists],
    )
}

pub(in super::super) fn restart_sakura<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(p, || {
        let opts = default_object(a[1])?;
        let run = opts.get(c"run")?;
        let wait = option(opts, c"wait", || {
            function(p, "wait", 1, 1, |p, a| promise_after(p, a[0]))
        })?;
        let native = native(p)?;
        let binaries = array(p)?;
        call(native, c"sakuraLauncherPaths", &[])?
            .for_each(|name| push(binaries, join_path(p, &[a[0], name])?))?;
        let restart = native.get(c"SakuraRestart")?.construct(&[])?;
        sakura_step(fields(
            p,
            &[
                ("app", a[0]),
                ("binaries", binaries),
                ("restart", restart),
                ("run", run),
                ("wait", wait),
            ],
        )?)
    })
}

fn sakura_step(p: L<'_>) -> Result<L<'_>> {
    let restart = p.get(c"restart")?;
    let command = call(restart, c"command", &[p.get(c"app")?, p.get(c"binaries")?])?;
    let delay = command.get(c"delay")?;
    let job = if delay.truthy()? {
        apply(p.get(c"wait")?, &[delay])?
    } else {
        apply(
            p.get(c"run")?,
            &[command.get(c"cmd")?, command.get(c"args")?],
        )?
    };
    let step = fields(p, &[("owner", p), ("command", command)])?;
    then(job, step, |step, a| {
        let p = step.get(c"owner")?;
        let command = step.get(c"command")?;
        let ok = command.get(c"delay")?.truthy()? || a[0].get(c"ok")?.truthy()?;
        let missing =
            !ok && command.get(c"checkMissing")?.truthy()? && a[0].get(c"code")?.is_number(1.)?;
        let done = call(
            p.get(c"restart")?,
            c"advance",
            &[flag(p, ok)?, flag(p, missing)?],
        )?;
        if !done.truthy()? {
            return sakura_step(p);
        }
        let message = done.get(c"message")?;
        if done.get(c"ok")?.truthy()? {
            Ok(message)
        } else {
            Err(p
                .global()?
                .get(c"Error")?
                .construct(&[message])?
                .throw_error())
        }
    })
}

pub(in super::super) fn diagnose_sakura<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let options = default_object(a[0])?;
    let base = option(options, c"home", || home(p))?;
    let dir = option(options, c"logDir", || {
        join_path(
            p,
            &[
                base,
                text(p, "Library")?,
                text(p, "Containers")?,
                text(p, "com.natfrp.launcher")?,
                text(p, "Data")?,
                text(p, "Library")?,
                text(p, "Application Support")?,
                text(p, "natfrp-service")?,
                text(p, "Logs")?,
            ],
        )
    })?;
    let list = option(options, c"readdirSync", || {
        require(p, "node:fs")?.get(c"readdirSync")
    })?;
    let read = option(options, c"readFileSync", || {
        require(p, "node:fs")?.get(c"readFileSync")
    })?;
    let time = option(options, c"now", || clock(p))?;
    call(
        native(p)?,
        c"sakuraLogResult",
        &[
            dir,
            fields(
                p,
                &[
                    ("list", list),
                    ("read", read),
                    ("join", require(p, "node:path")?.get(c"join")?),
                    ("now", time),
                ],
            )?,
        ],
    )
}

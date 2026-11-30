//! Managed terminal login routes and CLI account operations.
use super::*;

pub(super) fn account_deps<'a>(ports: L<'a>, deps: L<'a>, cli: &str) -> Result<L<'a>> {
    let opts = pick(
        deps,
        &[
            c"directories",
            c"createSessionRecord",
            c"disposeLoginTerminal",
        ],
    )?;
    fields(
        ports,
        &[("ports", ports), ("deps", opts), ("cli", text(ports, cli)?)],
    )
}
pub(super) fn terminal<'a>(ctx: L<'a>, req: L<'a>, res: L<'a>) -> Result<L<'a>> {
    async_result(ctx, || {
        let deps = ctx.get(c"deps")?;
        let cli = ctx.get(c"cli")?;
        let agy = cli.is_string("agy")?;
        let command = cli.is_string("commandcode")?;
        let addon = root(ctx)?.get(c"addon")?;
        let home = if agy {
            let home = string(fallback(
                req.optional(c"body")?.optional(c"home")?,
                "".into(),
            )?)?;
            if !home.truthy()? {
                return error(res, 400, "account home required", false);
            }
            call(root(ctx)?, c"ensureHome", &[home])?;
            home
        } else {
            undef(ctx)?
        };
        let dir = call(
            addon,
            c"loginTerminalDirectory",
            &[deps.get(c"directories")?, flag(ctx, command)?],
        )?;
        if !dir.truthy()? {
            return if command {
                error(res, 409, "请先添加一个项目目录，再打开登录终端。", true)
            } else if agy {
                error(res, 500, "no directory available", false)
            } else {
                fields(
                    ctx,
                    &[
                        ("ok", flag(ctx, false)?),
                        ("error", text(ctx, "no directory available")?),
                    ],
                )
            };
        }
        let login_env = if agy {
            call(addon, c"agyLoginEnvironment", &[home, req])?
        } else {
            undef(ctx)?
        };
        let frame = copy(
            ctx,
            &[
                ("addon", addon),
                ("dir", dir),
                ("loginEnv", login_env),
                ("res", res),
            ],
        )?;
        let dispose = deps.get(c"disposeLoginTerminal")?;
        let pending = if (agy && !callable(dispose)?) || dispose.undefined()? {
            undef(ctx)?
        } else {
            let flow = if cli.is_string("claude")? {
                text(ctx, "claude-auth-login")?
            } else {
                cat(ctx, &[cli, text(ctx, "-login")?])?
            };
            dispose.call_plain(&[flow])?
        };
        let created = then(pending, frame, |f, _| {
            let record = call(
                f.get(c"addon")?,
                c"loginTerminalRecord",
                &[f.get(c"cli")?, f.get(c"dir")?, f.get(c"loginEnv")?],
            )?;
            f.get(c"deps")?
                .get(c"createSessionRecord")?
                .call_plain(&[record])
        })?;
        then(created, frame, |f, a| {
            call(
                f.get(c"addon")?,
                c"loginTerminalResult",
                &[f.get(c"cli")?, a[0], f.get(c"res")?],
            )
        })
    })
}

fn opener<'a>(ports: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    function(
        account_deps(ports, args[0], "codex")?,
        "openCodexLoginSession",
        0,
        0,
        |ctx, _| terminal(ctx, undef(ctx)?, undef(ctx)?),
    )
}
fn read_commandcode<'a>(ports: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    let opts = default_object(args[0])?;
    let home = opts.get(c"home")?;
    let home = if home.undefined()? {
        call(ports, c"homedir", &[])?
    } else {
        home
    };
    let env = with_default(
        opts.get(c"env")?,
        ports.global()?.get(c"process")?.get(c"env")?,
    )?;
    let frame = fields(ports, &[("ports", ports), ("home", home)])?;
    let read = function(frame, "readLoginFile", 1, 1, |f, a| {
        call(root(f)?, c"readLoginFile", &[f.get(c"home")?, a[0]])
    })?;
    call(
        ports.get(c"addon")?,
        c"commandcodeLoginStatus",
        &[env, read],
    )
}

fn commandcode<'a>(ports: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    let app = args[0];
    let deps = args[1];
    let ctx = account_deps(ports, deps, "commandcode")?;
    let status = with_default(
        deps.get(c"getStatus")?,
        function(ports, "readCommandcodeLogin", 0, 1, read_commandcode)?,
    )?;
    call(
        app,
        c"get",
        &[
            text(app, "/api/commandcode/auth/status")?,
            function(status, "commandcodeStatus", 2, 2, |get, a| {
                let result = fields(get, &[("ok", flag(get, true)?)])?;
                result.spread_from(get.call_plain(&[])?)?;
                send(a[1], None, result)?;
                undef(get)
            })?,
        ],
    )?;
    call(
        app,
        c"post",
        &[
            text(app, "/api/commandcode/auth/login")?,
            function(ctx, "commandcodeLogin", 2, 2, |ctx, a| {
                recover(terminal(ctx, a[0], a[1])?, a[1], |res, _| {
                    error(res, 500, "无法打开 Command Code 登录终端。", true)?;
                    undef(res)
                })
            })?,
        ],
    )?;
    undef(ports)
}

fn codex<'a>(ports: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    let app = args[0];
    let deps = args[1];
    if !callable(app.optional(c"get")?)? || !callable(app.optional(c"post")?)? {
        return Err(ports.type_error("[codex-oauth] Express-compatible app is required"));
    }
    if !callable(deps.optional(c"getStatus")?)? {
        return Err(ports.type_error("[codex-oauth] getStatus is required"));
    }
    let open = deps.get(c"openLoginSession")?;
    let open = if callable(open)? {
        open
    } else {
        opener(ports, &mut [deps])?
    };
    let ctx = fields(ports, &[("addon", ports.get(c"addon")?), ("deps", deps)])?;
    call(
        app,
        c"get",
        &[
            text(app, "/api/codex/oauth/status")?,
            function(ctx, "codexStatus", 2, 2, |f, a| {
                let status = call(f.get(c"deps")?, c"getStatus", &[])?;
                send(
                    a[1],
                    None,
                    call(f.get(c"addon")?, c"codexLoginStatus", &[status])?,
                )?;
                undef(f)
            })?,
        ],
    )?;
    call(
        app,
        c"post",
        &[
            text(app, "/api/codex/oauth/login")?,
            function(open, "codexLogin", 2, 2, |open, a| {
                let res = a[1];
                let result = async_result(open, || open.call_plain(&[]))?;
                let reply = then(result, res, |res, a| {
                    let r = a[0];
                    if !r.optional(c"ok")?.truthy()? {
                        return send(
                            res,
                            Some(500),
                            fields(
                                res,
                                &[
                                    ("ok", flag(res, false)?),
                                    (
                                        "error",
                                        or(
                                            r.optional(c"error")?,
                                            text(res, "login session unavailable")?,
                                        )?,
                                    ),
                                ],
                            )?,
                        );
                    }
                    send(
                        res,
                        None,
                        fields(
                            res,
                            &[
                                ("ok", flag(res, true)?),
                                ("sessionId", r.get(c"sessionId")?),
                                ("reused", flag(res, r.get(c"reused")?.truthy()?)?),
                                (
                                    "hint",
                                    text(
                                        res,
                                        "在打开的终端里完成浏览器登录，登录后 multicc 会自动恢复",
                                    )?,
                                ),
                            ],
                        )?,
                    )
                })?;
                recover(reply, res, |res, a| {
                    send(
                        res,
                        Some(500),
                        fields(
                            res,
                            &[("ok", flag(res, false)?), ("error", a[0].get(c"message")?)],
                        )?,
                    )
                })
            })?,
        ],
    )?;
    undef(ports)
}

fn agy<'a>(ports: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    let app = args[0];
    let deps = default_object(args[1])?;
    if !callable(app.optional(c"post")?)? {
        return Err(ports.type_error("[agy-accounts] Express-compatible app is required"));
    }
    if !callable(deps.get(c"createSessionRecord")?)? {
        return Err(ports.type_error("[agy-accounts] createSessionRecord is required"));
    }
    let ctx = account_deps(ports, deps, "agy")?;
    let route = function(ctx, "agyLogin", 2, 2, |ctx, a| terminal(ctx, a[0], a[1]))?;
    let wrap = deps.get(c"asyncHandler")?;
    let h = if callable(wrap)? {
        wrap.call_plain(&[route])?
    } else {
        route
    };
    call(
        app,
        c"post",
        &[text(app, "/api/agy/accounts/:id/login-terminal")?, h],
    )?;
    undef(ports)
}

fn keys<'a>(ports: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    let app = args[0];
    let deps = default_object(args[1])?;
    if !callable(app.optional(c"get")?)? {
        return Err(ports.type_error("[cli-key-accounts] Express-compatible app is required"));
    }
    let store = deps.get(c"store")?;
    if !callable(store.optional(c"list")?)? {
        return Err(ports.type_error("[cli-key-accounts] deps.store is required"));
    }
    let owner = deps.get(c"sessionPersistence")?;
    if !callable(owner.optional(c"mutate")?)? {
        return Err(ports
            .type_error("[cli-key-accounts] deps.sessionPersistence (with mutate) is required"));
    }
    let frame = fields(
        ports,
        &[("ports", ports), ("persistence", owner), ("store", store)],
    )?;
    let release = function(frame, "release", 2, 2, |f, a| {
        let ref_ctx = fields(
            f,
            &[
                ("release", root(f)?.get(c"releaseCliAccountReferences")?),
                ("cli", a[0]),
                ("id", a[1]),
            ],
        )?;
        let mutate = function(ref_ctx, "releaseReferences", 1, 1, |s, a| {
            s.get(c"release")?
                .call_plain(&[a[0], s.get(c"cli")?, s.get(c"id")?])
        })?;
        call(
            f.get(c"persistence")?,
            c"mutate",
            &[text(f, "http.cli-account-delete")?, mutate],
        )
    })?;
    for (method, action, path) in [
        (c"get", "list", "/api/cli-accounts/:cli"),
        (c"post", "create", "/api/cli-accounts/:cli"),
        (c"patch", "update", "/api/cli-accounts/:cli/:id"),
        (c"delete", "delete", "/api/cli-accounts/:cli/:id"),
    ] {
        let ctx = copy(
            frame,
            &[("action", text(frame, action)?), ("release", release)],
        )?;
        call(
            app,
            method,
            &[
                text(app, path)?,
                function(ctx, "cliAccount", 2, 2, |f, a| {
                    let ports = root(f)?;
                    call(
                        ports.get(c"addon")?,
                        c"cliAccountResponse",
                        &[
                            f.get(c"action")?,
                            f.get(c"store")?,
                            ports.get(c"isKeyAccountCli")?,
                            f.get(c"release")?,
                            a[0],
                            a[1],
                        ],
                    )
                })?,
            ],
        )?;
    }
    undef(ports)
}

pub(super) fn install<'a>(ports: L<'a>, api: L<'a>) -> Result<()> {
    let mounts = defaulted_methods(
        ports,
        &[
            ("createLoginSessionOpener", 1, 1, opener),
            ("readCommandcodeLogin", 0, 1, read_commandcode),
            ("mountCommandcodeAuthRoutes", 2, 2, commandcode),
            ("mountCodexOAuthRoutes", 2, 2, codex),
            ("mountAgyAccountRoutes", 2, 2, agy),
            ("mountCliKeyAccountRoutes", 1, 2, keys),
        ],
    )?;
    api.spread_from(mounts)?;
    api.set(c"CODEX_LOGIN_SESSION_ID", text(ports, "codex-login")?)?;
    for key in [c"AGY_LOGIN_FLOW", c"AGY_LOGIN_SESSION_ID"] {
        api.set(key, text(ports, "agy-login")?)?;
    }
    Ok(())
}

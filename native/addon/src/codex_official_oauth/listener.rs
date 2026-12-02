use super::*;

const PAGE_OK:&str="<!doctype html><meta charset=\"utf-8\"><title>multicc</title><body style=\"font-family:system-ui;padding:2em\">✅ 登录完成，可以关闭本页，回到 multicc 查看账号。<br>Login complete — you can close this tab.</body>";
const PAGE_ERR:&str="<!doctype html><meta charset=\"utf-8\"><title>multicc</title><body style=\"font-family:system-ui;padding:2em\">❌ 登录失败，请回 multicc 重试。<br>Login failed — please retry from multicc.</body>";

fn attempt<'a>(ctx: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let port = call(ctx.get(c"list")?, c"shift", &[])?;
    let p = ctx.get(c"ports")?;
    if port.nullish()? {
        let labels = array(ctx)?;
        ctx.get(c"failures")?.for_each(|failure| {
            push(
                labels,
                cat(
                    ctx,
                    &[
                        failure.get(c"port")?,
                        text(ctx, ": ")?,
                        failure.get(c"message")?,
                    ],
                )?,
            )
        })?;
        return ctx.get(c"reject")?.call_plain(&[error(
            p,
            cat(
                ctx,
                &[
                    text(ctx, "codex 回调端口都被占用（")?,
                    join(labels, "; ")?,
                    text(ctx, "）")?,
                ],
            )?,
            null(ctx)?,
        )?]);
    }
    let server = call(p.get(c"http")?, c"createServer", &[])?;
    let state = fields(ctx, &[("ctx", ctx), ("port", port), ("server", server)])?;
    let on_error = function(state, "onError", 1, 1, |state, a| {
        let ctx = state.get(c"ctx")?;
        let server = state.get(c"server")?;
        let p = ctx.get(c"ports")?;
        call(
            server,
            c"removeListener",
            &[text(ctx, "listening")?, state.get(c"onListening")?],
        )?;
        ctx.catch(|| call(server, c"close", &[]))?;
        push(
            ctx.get(c"failures")?,
            fields(
                ctx,
                &[
                    ("port", state.get(c"port")?),
                    ("message", a[0].get(c"message")?),
                ],
            )?,
        )?;
        if a[0].truthy()? && eq(a[0].get(c"code")?, "EADDRINUSE")? {
            return attempt(ctx, &mut []);
        }
        ctx.get(c"reject")?.call_plain(&[error(
            p,
            cat(
                ctx,
                &[
                    text(ctx, "无法监听回调端口 ")?,
                    state.get(c"port")?,
                    text(ctx, ": ")?,
                    a[0].get(c"message")?,
                ],
            )?,
            null(ctx)?,
        )?])
    })?;
    state.set(c"onError", on_error)?;
    let on_listening = function(state, "onListening", 0, 0, |state, _| {
        let ctx = state.get(c"ctx")?;
        let server = state.get(c"server")?;
        call(
            server,
            c"removeListener",
            &[text(ctx, "error")?, state.get(c"onError")?],
        )?;
        let bound = call(server, c"address", &[])?;
        let bound_port = if bound.truthy()? {
            bound.get(c"port")?
        } else {
            bound
        };
        ctx.get(c"resolve")?.call_plain(&[fields(
            ctx,
            &[
                ("server", server),
                ("port", or(bound_port, state.get(c"port")?)?),
            ],
        )?])
    })?;
    state.set(c"onListening", on_listening)?;
    call(server, c"once", &[text(ctx, "error")?, on_error])?;
    call(server, c"once", &[text(ctx, "listening")?, on_listening])?;
    call(server, c"listen", &[port, ctx.get(c"host")?])?;
    undef(ctx)
}
fn finish<'a>(ctx: L<'a>, settle: L<'a>) -> Result<L<'a>> {
    if ctx.get(c"settled")?.truthy()? {
        return undef(ctx);
    }
    ctx.set(c"settled", flag(ctx, true)?)?;
    ctx.global()?
        .get(c"clearTimeout")?
        .call_plain(&[ctx.get(c"timer")?])?;
    let server = ctx.get(c"server")?;
    if ctx
        .catch(|| {
            call(
                server,
                c"close",
                &[function(settle, "", 0, 0, |settle, _| {
                    settle.call_plain(&[])
                })?],
            )?;
            if callable(server.get(c"closeIdleConnections")?)? {
                call(server, c"closeIdleConnections", &[])?;
            }
            undef(ctx)
        })?
        .is_none()
    {
        settle.call_plain(&[])?;
    }
    undef(ctx)
}
fn settle<'a>(ctx: L<'a>, value: L<'a>, reject: bool) -> Result<L<'a>> {
    let p = fields(
        ctx,
        &[
            ("ctx", ctx),
            ("value", value),
            ("reject", flag(ctx, reject)?),
        ],
    )?;
    finish(
        ctx,
        function(p, "", 0, 0, |p, _| {
            let key = if p.get(c"reject")?.truthy()? {
                c"reject"
            } else {
                c"resolve"
            };
            p.get(c"ctx")?.get(key)?.call_plain(&[p.get(c"value")?])
        })?,
    )
}
fn query<'a>(url: L<'a>, key: &str) -> Result<L<'a>> {
    call(url.get(c"searchParams")?, c"get", &[text(url, key)?])
}
fn incoming<'a>(ctx: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let req = a[0];
    let res = a[1];
    let p = ctx.get(c"ports")?;
    let url = ctx.catch(|| {
        ctx.global()?.get(c"URL")?.construct(&[
            or(req.get(c"url")?, text(ctx, "/")?)?,
            cat(ctx, &[text(ctx, "http://")?, ctx.get(c"host")?])?,
        ])
    })?;
    let Some(url) = url else {
        call(res, c"writeHead", &[num(ctx, 400.)?])?;
        return call(res, c"end", &[]);
    };
    if !eq(url.get(c"pathname")?, CALLBACK)? {
        call(
            res,
            c"writeHead",
            &[
                num(ctx, 404.)?,
                fields(ctx, &[("connection", text(ctx, "close")?)])?,
            ],
        )?;
        return call(res, c"end", &[]);
    }
    let error_value = query(url, "error")?;
    let code = or(query(url, "code")?, text(ctx, "")?)?;
    let state = or(query(url, "state")?, text(ctx, "")?)?;
    let failed = error_value.truthy()? || !code.truthy()?;
    call(
        res,
        c"writeHead",
        &[
            num(ctx, 200.)?,
            fields(
                ctx,
                &[
                    ("content-type", text(ctx, "text/html; charset=utf-8")?),
                    ("connection", text(ctx, "close")?),
                ],
            )?,
        ],
    )?;
    call(
        res,
        c"end",
        &[text(ctx, if failed { PAGE_ERR } else { PAGE_OK })?],
    )?;
    if failed {
        settle(
            ctx,
            error(
                p,
                cat(
                    ctx,
                    &[
                        text(ctx, "authorization failed: ")?,
                        or(error_value, text(ctx, "missing code")?)?,
                    ],
                )?,
                null(ctx)?,
            )?,
            true,
        )
    } else {
        settle(
            ctx,
            fields(ctx, &[("code", code), ("state", state)])?,
            false,
        )
    }
}
fn submit<'a>(ctx: L<'a>, raw: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let expected = with_default(options, obj(ctx)?)?.get(c"expectedState")?;
    let p = ctx.get(c"ports")?;
    if ctx.get(c"settled")?.truthy()? {
        return fault(p, "this sign-in is over; start it again");
    }
    let value = call(string(coalesce(raw, text(ctx, "")?)?)?, c"trim", &[])?;
    if !value.truthy()? {
        return fault(p, "paste the address the browser ended on");
    }
    let parsed = if call(regex(ctx, "^https?://", "i")?, c"test", &[value])?.truthy()? {
        let Some(url) = ctx.catch(|| ctx.global()?.get(c"URL")?.construct(&[value]))? else {
            return fault(p, "that address is not a valid URL");
        };
        let host = call(clean(url.get(c"hostname")?)?, c"toLowerCase", &[])?;
        if !["localhost", "127.0.0.1", "::1", "[::1]"].contains(&s(host)?.as_str()) {
            return fault(
                p,
                "that address is not a loopback callback for this sign-in",
            );
        }
        let port = url.get(c"port")?;
        let port = if port.truthy()? {
            port
        } else {
            text(
                ctx,
                if eq(url.get(c"protocol")?, "https:")? {
                    "443"
                } else {
                    "80"
                },
            )?
        };
        if !string(port)?.equals(string(ctx.get(c"port")?)?)? {
            return fault(
                p,
                "that address is from a different sign-in (port mismatch)",
            );
        }
        if !eq(url.get(c"pathname")?, CALLBACK)? {
            return fault(p, "that address is not a sign-in callback");
        }
        let code = or(query(url, "code")?, text(ctx, "")?)?;
        let state = or(query(url, "state")?, text(ctx, "")?)?;
        if !code.truthy()? {
            return fault(p, "that callback address has no code");
        }
        fields(ctx, &[("code", code), ("state", state)])?
    } else {
        let hash = call(value, c"indexOf", &[text(ctx, "#")?])?.number()?;
        if hash <= 0. || hash == length(value)? as f64 - 1. || matches(value, r"\s")? {
            return fault(
                p,
                "paste the whole callback address, or the code shown as code#state",
            );
        }
        fields(
            ctx,
            &[
                ("code", slice(value, 0., Some(hash))?),
                ("state", slice(value, hash + 1., None)?),
            ],
        )?
    };
    if expected.truthy()? && !parsed.get(c"state")?.truthy()? {
        return fault(p, "that callback address has no state to verify");
    }
    if expected.truthy()? && !parsed.get(c"state")?.equals(expected)? {
        return fault(p, "state mismatch (possible CSRF) — login discarded");
    }
    settle(ctx, parsed, false)
}
pub(super) fn open<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(p, || {
        let options = with_default(a[0], obj(p)?)?;
        let ports = with_default(options.get(c"ports")?, p.get(c"callbackPorts")?)?;
        let timeout = with_default(options.get(c"timeoutMs")?, num(p, 300000.)?)?;
        let host = with_default(options.get(c"host")?, text(p, HOST)?)?;
        let ctx = fields(
            p,
            &[
                ("ports", p),
                ("candidates", ports),
                ("host", host),
                ("timeout", timeout),
            ],
        )?;
        let executor = function(ctx, "", 2, 2, |ctx, a| {
            ctx.set(c"resolve", a[0])?;
            ctx.set(c"reject", a[1])?;
            ctx.set(c"list", list(ctx.get(c"candidates")?)?)?;
            ctx.set(c"failures", array(ctx)?)?;
            attempt(ctx, &mut [])
        })?;
        then(
            p.global()?.get(c"Promise")?.construct(&[executor])?,
            ctx,
            |ctx, a| {
                let result = a[0];
                ctx.set(c"server", result.get(c"server")?)?;
                ctx.set(c"port", result.get(c"port")?)?;
                let executor = function(ctx, "", 2, 2, |ctx, a| {
                    ctx.set(c"resolve", a[0])?;
                    ctx.set(c"reject", a[1])?;
                    call(
                        ctx.get(c"server")?,
                        c"on",
                        &[text(ctx, "request")?, function(ctx, "", 2, 2, incoming)?],
                    )?;
                    let timer = ctx.global()?.get(c"setTimeout")?.call_plain(&[
                        function(ctx, "", 0, 0, |ctx, _| {
                            let p = ctx.get(c"ports")?;
                            settle(
                                ctx,
                                error(
                                    p,
                                    text(ctx, "login timed out waiting for the browser callback")?,
                                    null(ctx)?,
                                )?,
                                true,
                            )
                        })?,
                        ctx.get(c"timeout")?,
                    ])?;
                    ctx.set(c"timer", timer)?;
                    if callable(timer.get(c"unref")?)? {
                        call(timer, c"unref", &[])?;
                    }
                    undef(ctx)
                })?;
                let promise = ctx.global()?.get(c"Promise")?.construct(&[executor])?;
                recover(promise, ctx, |ctx, _| undef(ctx))?;
                let out = fields(
                    ctx,
                    &[
                        ("port", ctx.get(c"port")?),
                        ("redirectUri", redirect(ctx, ctx.get(c"port")?)?),
                        ("promise", promise),
                    ],
                )?;
                out.spread_from(defaulted_methods(
                    ctx,
                    &[
                        ("submit", 1, 2, |ctx, a| submit(ctx, a[0], a[1])),
                        ("cancel", 0, 0, |ctx, _| {
                            finish(ctx, function(ctx, "", 0, 0, |ctx, _| undef(ctx))?)
                        }),
                    ],
                )?)?;
                Ok(out)
            },
        )
    })
}

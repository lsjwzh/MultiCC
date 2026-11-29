use super::*;
pub(super) fn quota<'a>(ctx: L<'a>, kind: &str, bars: bool) -> Result<L<'a>> {
    let b = body(ctx)?;
    let d = deps(ctx)?;
    let mut args = Vec::new();
    let key = match kind {
        "opencode" => c"fetchOpenCodeUsage",
        "qoder" => c"fetchQoderUsage",
        "codex" => c"fetchCodexUsage",
        "ark" => c"fetchArkUsage",
        "kimi" => c"fetchKimiUsage",
        "aliyun" if !bars => c"fetchAliyunUsage",
        _ => return unknown(ctx),
    };
    ctx.set(c"kind", text(ctx, kind)?)?;
    ctx.set(c"bars", flag(ctx, bars)?)?;
    let fetch = async_result(ctx, || {
        match kind {
            "codex" if !bars => {
                let opts = obj(ctx)?;
                let id = as_text(b.get(c"account")?)?;
                if id.truthy()? {
                    let resolver = d.get(c"resolveAccountAuthFile")?;
                    if !callable(resolver)? {
                        return fields(ctx, &[("mode", text(ctx, "disabled")?)]);
                    }
                    let file = resolver.call(d, &[id])?;
                    if !file.truthy()? {
                        return fields(ctx, &[("mode", text(ctx, "missing")?)]);
                    }
                    opts.set(c"authFile", file)?;
                }
                let fetch = d.get(c"codexFetch")?;
                if callable(fetch)? {
                    opts.set(c"fetch", fetch)?;
                }
                args.extend_from_slice(&[undef(ctx)?, opts]);
            }
            "kimi" => {
                let host = if bars {
                    fallback(b.get(c"host")?, "".into())?
                } else {
                    as_text(b.get(c"host")?)?
                };
                args.push(host);
                if !bars {
                    args.extend_from_slice(&[
                        clock(ctx)?,
                        or(d.get(c"kimiUsageDeps")?, obj(ctx)?)?,
                    ]);
                }
            }
            "aliyun" => {
                args.extend_from_slice(&[clock(ctx)?, or(d.get(c"aliyunUsageDeps")?, obj(ctx)?)?])
            }
            _ => {}
        }
        then(call(d, key, &args)?, ctx, |ctx, a| {
            let result = a[0];
            let out = fields(ctx, &[("result", result)])?;
            let kind = ctx.get(c"kind")?;
            let b = body(ctx)?;
            if !kind.is_string("ark")? && !kind.is_string("kimi")? {
                return Ok(out);
            }
            let payload = fields(ctx, &[("kind", kind), ("result", result)])?;
            let bars = ctx.get(c"bars")?.is_true()?;
            if kind.is_string("ark")? {
                payload.set(
                    c"baseUrl",
                    if bars {
                        fallback(b.get(c"baseUrl")?, "".into())?
                    } else {
                        as_text(b.get(c"baseUrl")?)?
                    },
                )?;
            } else {
                payload.set(
                    c"host",
                    if bars {
                        fallback(b.get(c"host")?, "".into())?
                    } else {
                        as_text(b.get(c"host")?)?
                    },
                )?;
                if !bars {
                    let cached = call(deps(ctx)?, c"rememberKimiBalance", &[result])?;
                    out.set(c"cached", cached)?;
                    payload.set(c"opts", fields(ctx, &[("cached", cached)])?)?;
                }
            }
            record(ctx, payload, out)
        })
    })?;
    recover(fetch, ctx, |ctx, _| {
        let out = threw(ctx)?;
        let kind = ctx.get(c"kind")?;
        let b = body(ctx)?;
        if ctx.get(c"bars")?.is_true()? || (!kind.is_string("ark")? && !kind.is_string("kimi")?) {
            return Ok(out);
        }
        let ark = kind.is_string("ark")?;
        let result = fields(
            ctx,
            &[
                ("status", text(ctx, "unavailable")?),
                (
                    "error",
                    text(
                        ctx,
                        if ark {
                            "ark quota fetch failed"
                        } else {
                            "kimi quota fetch failed"
                        },
                    )?,
                ),
            ],
        )?;
        let payload = fields(
            ctx,
            &[
                ("kind", kind),
                ("result", result),
                (
                    if ark { "baseUrl" } else { "host" },
                    fallback(
                        b.get(if ark { c"rawBaseUrl" } else { c"rawHost" })?,
                        "".into(),
                    )?,
                ),
            ],
        )?;
        let done = record(ctx, payload, out)?;
        if ark {
            Ok(done)
        } else {
            then(done, ctx, |ctx, a| {
                a[0].set(c"cached", call(deps(ctx)?, c"lastKimiBalance", &[])?)?;
                Ok(a[0])
            })
        }
    })
}
fn failed<'a>(ctx: L<'a>, e: L<'a>) -> Result<L<'a>> {
    let out = threw(ctx)?;
    out.set(
        c"message",
        if e.truthy()? {
            with_default(e.get(c"message")?, null(ctx)?)?
        } else {
            null(ctx)?
        },
    )?;
    Ok(out)
}
pub(super) fn ark_command<'a>(ctx: L<'a>, op: &str) -> Result<L<'a>> {
    let d = deps(ctx)?;
    if op == "ark.install" {
        let job = then(invoke(d, c"installArkcli", &[])?, ctx, |ctx, a| {
            let ok = a[0].get(c"ok")?.truthy()?;
            let out = fields(ctx, &[("ok", flag(ctx, ok)?)])?;
            if !ok {
                let err = a[0].get(c"error")?;
                if !err.undefined()? {
                    out.set(c"error", err)?;
                }
            }
            Ok(out)
        })?;
        return recover(job, ctx, |ctx, a| failed(ctx, a[0]));
    }
    let bin = call(d, c"resolveArkcliBin", &[])?;
    if !bin.truthy()? {
        return fields(ctx, &[("mode", text(ctx, "needs_install")?)]);
    }
    let launch = || {
        let args = list(bin.get(c"prefix")?)?;
        for arg in ["auth", "login", "volc-sso"] {
            push(args, text(ctx, arg)?)?;
        }
        let opts = fields(
            ctx,
            &[
                ("detached", flag(ctx, true)?),
                ("stdio", text(ctx, "ignore")?),
                ("env", ctx.global()?.get(c"process")?.get(c"env")?),
            ],
        )?;
        let child = call(d, c"spawn", &[bin.get(c"cmd")?, args, opts])?;
        call(child, c"unref", &[])?;
        fields(
            ctx,
            &[
                ("status", text(ctx, "started")?),
                ("pid", fallback(child.get(c"pid")?, V::Null)?),
            ],
        )
    };
    match launch() {
        Ok(v) => Ok(v),
        Err(e) => failed(ctx, caught_value(ctx, e)?),
    }
}

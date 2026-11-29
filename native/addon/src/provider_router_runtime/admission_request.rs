//! The observation and watchdog capture the admitted attempt for this request,
//! including when transport callbacks arrive outside its async context.
use super::*;
pub(super) fn invoke<'a>(s: L<'a>, req: L<'a>, res: L<'a>, next: L<'a>) -> Result<L<'a>> {
    let protocol = s.get(c"protocol")?;
    let route = if eq(protocol, "codex")? && req.optional(c"params")?.truthy()? {
        let params = req.get(c"params")?;
        let parts = array_of(
            s,
            &[
                params.get(c"providerId")?,
                params.get(c"sessionId")?,
                params.get(c"role")?,
            ],
        )?;
        guard::classify(s, protocol, parts)?
    } else {
        guard::classify(s, protocol, guard::segments(req)?)?
    };
    let scoped = eq(route.get(c"scope")?, "attempt")?;
    let ctx = fields(s, &[("attemptScoped", flag(s, scoped)?), ("response", res)])?;
    if scoped {
        ctx.set(c"sessionId", route.get(c"sessionId")?)?;
        ctx.set(c"mainProviderId", route.get(c"providerId")?)?;
        ctx.set(c"role", route.get(c"role")?)?;
    }
    let owner = copy(
        s,
        &[("ctx", ctx), ("res", res), ("req", req), ("next", next)],
    )?;
    let observed = call(
        root(s)?.get(c"outcome")?,
        c"observeProxyRequest",
        &[
            protocol,
            req,
            res,
            function(owner, "", 2, 2, outcome)?,
            function(owner, "", 0, 0, |p, _| {
                let watch = p.get(c"ctx")?.get(c"stall")?;
                flag(
                    p,
                    !watch.nullish()? && call(watch, c"handleNativeDisconnect", &[])?.is_true()?,
                )
            })?,
        ],
    )?;
    ctx.set(c"observation", observed)?;
    let opts = s.get(c"options")?;
    let watch = call(
        root(s)?.get(c"stallWatch")?,
        c"createProxyStallWatch",
        &[fields(
            s,
            &[
                ("protocol", protocol),
                ("req", req),
                ("res", res),
                ("observation", observed),
                ("setTimeout", opts.get(c"setTimeout")?),
                ("clearTimeout", opts.get(c"clearTimeout")?),
                ("now", opts.get(c"now")?),
                ("sessionId", ctx.get(c"sessionId")?),
                ("providerId", ctx.get(c"mainProviderId")?),
                ("role", ctx.get(c"role")?),
                (
                    "onStall",
                    function(owner, "onStall", 1, 1, |p, a| {
                        let detail = a[0];
                        let ctx = p.get(c"ctx")?;
                        let report = fields(
                            p,
                            &[
                                ("protocol", p.get(c"protocol")?),
                                ("stage", text(p, "stall_watchdog")?),
                                (
                                    "providerId",
                                    choose(
                                        detail.get(c"providerId")?,
                                        ctx.get(c"mainProviderId")?,
                                    )?,
                                ),
                                (
                                    "sessionId",
                                    choose(detail.get(c"sessionId")?, ctx.get(c"sessionId")?)?,
                                ),
                                ("role", choose(detail.get(c"role")?, ctx.get(c"role")?)?),
                                ("reason", detail.get(c"code")?),
                                ("timeoutMs", detail.get(c"timeoutMs")?),
                            ],
                        )?;
                        guard::rejection(p, report)?;
                        let opts = p.get(c"options")?;
                        if callable(opts.get(c"onStall")?)? {
                            call(opts, c"onStall", &[detail])
                        } else {
                            undef(p)
                        }
                    })?,
                ),
            ],
        )?],
    )?;
    ctx.set(c"stall", watch)?;
    let result = (|| {
        let run = function(owner, "call", 0, 0, |p, _| {
            p.get(c"handler")?
                .call_plain(&[p.get(c"req")?, p.get(c"res")?, p.get(c"next")?])
        })?;
        let watch_owner = copy(owner, &[("invokeHandler", run)])?;
        let wrapped = function(watch_owner, "", 0, 0, |p, _| {
            call(
                root(p)?.get(c"connectWatch")?,
                c"withModelConnectWatch",
                &[p.get(c"ctx")?, p.get(c"invokeHandler")?],
            )
        })?;
        call(s.get(c"contexts")?, c"run", &[ctx, wrapped])
    })();
    let result = match result {
        Ok(v) => v,
        Err(err) => {
            let error = caught_value(s, err)?;
            return failure(owner, error);
        }
    };
    if result.truthy()? && callable(result.get(c"then")?)? {
        call(
            result,
            c"catch",
            &[function(owner, "", 1, 1, |p, a| failure(p, a[0]))?],
        )
    } else {
        Ok(result)
    }
}
fn choose<'a>(a: L<'a>, b: L<'a>) -> Result<L<'a>> {
    or(a, or(b, text(a, "")?)?)
}
fn outcome<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let ctx = p.get(c"ctx")?;
    let opts = p.get(c"options")?;
    let attempt = ctx.get(c"attempt")?;
    if !attempt.truthy()? || !callable(opts.get(c"onOutcome")?)? {
        return undef(p);
    }
    let event = a[1];
    let out = copy(
        attempt,
        &[
            ("roleKind", ctx.get(c"role")?),
            ("routeAttribution", text(p, "exact")?),
            (
                "providerId",
                or(ctx.get(c"providerId")?, ctx.get(c"mainProviderId")?)?,
            ),
            ("status", event.get(c"status")?),
            ("statusCode", event.get(c"statusCode")?),
            ("errorCode", event.get(c"errorCode")?),
        ],
    )?;
    let timeout = event.get(c"timeoutMs")?;
    if finite(timeout)? {
        out.set(c"timeoutMs", timeout)?;
    }
    let detail = event.get(c"errorDetail")?;
    if detail.truthy()? {
        out.set(c"errorDetail", detail)?;
    }
    let rejection = event.get(c"rejection")?;
    if !rejection.nullish()? {
        out.set(c"rejection", rejection)?;
    }
    out.set(c"proxyOutcome", a[0])?;
    let watch = ctx.get(c"stall")?;
    for (key, method) in [
        (c"requestDeadlineAt", c"deadlineAt"),
        (c"modelProgress", c"progressed"),
    ] {
        out.set(
            key,
            if watch.nullish()? {
                undef(p)?
            } else {
                call(watch, method, &[])?
            },
        )?;
    }
    call(opts, c"onOutcome", &[out])?;
    undef(p)
}
fn failure<'a>(s: L<'a>, error: L<'a>) -> Result<L<'a>> {
    let ctx = s.get(c"ctx")?;
    call(ctx.get(c"stall")?, c"dispose", &[])?;
    let open = ctx.get(c"openActivity")?;
    let opts = s.get(c"options")?;
    if open.truthy()? {
        ctx.set(c"openActivity", null(s)?)?;
        if callable(opts.get(c"onActivity")?)? {
            s.catch(|| {
                call(
                    opts,
                    c"onActivity",
                    &[copy(
                        open,
                        &[
                            ("phase", text(s, "end")?),
                            ("status", text(s, "error")?),
                            (
                                "errorCode",
                                string(or(
                                    error.optional(c"code")?,
                                    text(s, "PROXY_HANDLER_FAILED")?,
                                )?)?,
                            ),
                        ],
                    )?],
                )
            })?;
        }
    }
    if error.instance_of(root(s)?.get(c"AdmissionError")?)? {
        let reason = error.get(c"reason")?;
        let detail = fields(
            s,
            &[
                ("protocol", s.get(c"protocol")?),
                ("stage", text(s, "getProvider")?),
                (
                    "providerId",
                    choose(
                        error.get(c"providerId")?,
                        or(ctx.get(c"providerId")?, ctx.get(c"mainProviderId")?)?,
                    )?,
                ),
                (
                    "sessionId",
                    choose(error.get(c"sessionId")?, ctx.get(c"sessionId")?)?,
                ),
                ("role", choose(error.get(c"role")?, ctx.get(c"role")?)?),
                ("reason", or(reason, text(s, "attempt_not_active")?)?),
            ],
        )?;
        guard::rejection(s, detail)?;
        return guard::reject(s, s.get(c"res")?, reason);
    }
    let next = s.get(c"next")?;
    if callable(next)? {
        next.call_plain(&[error])
    } else {
        Err(error.throw_error())
    }
}

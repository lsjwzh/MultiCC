use super::*;
use std::ffi::CStr;
pub(super) fn context(s: L<'_>) -> Result<L<'_>> {
    call(s.get(c"contexts")?, c"getStore", &[])
}
fn stall<'a>(s: L<'a>, key: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    let watch = context(s)?.optional(c"stall")?;
    if watch.nullish()? {
        undef(s)
    } else {
        call(watch, key, args)
    }
}
fn optional_method<'a>(s: L<'a>, key: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    let opts = s.get(c"options")?;
    let f = opts.get(key)?;
    if f.nullish()? {
        undef(s)
    } else {
        f.call(opts, args)
    }
}
pub(super) fn create<'a>(ports: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let protocol = call(
        guard::clean(options.get(c"protocol")?)?,
        c"toLowerCase",
        &[],
    )?;
    let auth = options.get(c"authorizeProxyRequest")?;
    let provider = options.get(c"getProvider")?;
    if !(eq(protocol, "claude")? || eq(protocol, "codex")?)
        || !callable(auth)?
        || !callable(provider)?
    {
        return Err(ports.type_error("provider proxy admission ports are required"));
    }
    let state = fields(
        ports,
        &[
            ("ports", ports),
            ("options", options),
            ("protocol", protocol),
            ("authorize", auth),
            ("provider", provider),
            ("contexts", ports.get(c"AsyncLocalStorage")?.construct(&[])?),
        ],
    )?;
    let key = if eq(protocol, "claude")? {
        "use"
    } else {
        "post"
    };
    let mount = function(state, key, 2, 2, |s, a| {
        let owner = copy(s, &[("handler", a[1])])?;
        let handler = function(owner, "", 3, 3, |s, a| {
            admission_request::invoke(s, a[0], a[1], a[2])
        })?;
        let verb = if eq(s.get(c"protocol")?, "claude")? {
            c"use"
        } else {
            c"post"
        };
        call(s.get(c"options")?.get(c"app")?, verb, &[a[0], handler])
    })?;
    let out = methods(
        state,
        &[
            ("getProvider", 2, |p, a| lookup(p, a[0], a[1], false)),
            ("getProviderAsync", 2, |p, a| {
                async_result(p, || lookup(p, a[0], a[1], true))
            }),
            ("onActivity", 1, |s, a| {
                let ctx = context(s)?;
                let e = a[0];
                if ctx.truthy()? && e.truthy()? {
                    let phase = e.get(c"phase")?;
                    if eq(phase, "request")? {
                        ctx.set(c"openActivity", spread(e)?)?;
                        ctx.set(
                            c"role",
                            or(e.get(c"roleKind")?, or(e.get(c"role")?, ctx.get(c"role")?)?)?,
                        )?;
                        ctx.set(
                            c"providerId",
                            or(e.get(c"providerId")?, ctx.get(c"mainProviderId")?)?,
                        )?;
                    } else if eq(phase, "end")? {
                        ctx.set(c"openActivity", null(s)?)?;
                    }
                }
                let opts = s.get(c"options")?;
                if callable(opts.get(c"onActivity")?)? {
                    call(opts, c"onActivity", &[e])
                } else {
                    undef(s)
                }
            }),
            ("onUsageEvent", 1, |s, a| {
                let ctx = context(s)?;
                let e = a[0];
                let outcome = if ctx.truthy()? {
                    call(ctx.get(c"observation")?, c"settle", &[e])?
                } else {
                    null(s)?
                };
                let opts = s.get(c"options")?;
                if !callable(opts.get(c"onUsageEvent")?)? {
                    return undef(s);
                }
                let event = spread(e)?;
                if outcome.truthy()? {
                    event.set(c"proxyOutcome", outcome)?;
                }
                call(opts, c"onUsageEvent", &[event])
            }),
            ("onDelta", 2, |s, a| {
                let ty = a[0].optional(c"type")?;
                let progressed = ((eq(ty, "text")? || eq(ty, "reasoning")?)
                    && a[0].get(c"text")?.optional(c"length")?.truthy()?)
                    || (eq(ty, "tool")?
                        && a[0]
                            .get(c"tool")?
                            .optional(c"arguments")?
                            .optional(c"length")?
                            .truthy()?);
                if progressed {
                    stall(s, c"noteProgress", &[])?;
                }
                optional_method(s, c"onDelta", a)
            }),
            ("onTransportMetrics", 2, |s, a| {
                optional_method(s, c"onTransportMetrics", a)
            }),
            ("nativeConnectTimeoutMs", 0, |s, _| {
                if !stall(s, c"isArmed", &[])?.truthy()? {
                    return undef(s);
                }
                let ms = num(
                    s,
                    context(s)?
                        .get(c"attempt")?
                        .optional(c"connectTimeoutMs")?
                        .number()?,
                )?;
                if safe_integer(ms)? && ms.number()? > 0. && ms.number()? <= 2147483647. {
                    Ok(ms)
                } else {
                    undef(s)
                }
            }),
            ("nativeConnectTimedOut", 0, |s, _| {
                stall(s, c"connectTimeout", &[])?;
                undef(s)
            }),
            ("nativeStreamStarted", 1, |s, a| {
                flag(s, stall(s, c"useNativeProgress", a)?.is_true()?)
            }),
            ("nativeStreamProgress", 0, |s, _| {
                stall(s, c"noteProgress", &[])?;
                undef(s)
            }),
            ("nativeStreamTimedOut", 2, |s, a| {
                stall(s, c"nativeStreamTimeout", a)?;
                undef(s)
            }),
        ],
    )?;
    out.set(c"app", freeze(fields(state, &[(key, mount)])?)?)?;
    freeze(out)
}
fn lookup<'a>(s: L<'a>, app: L<'a>, id: L<'a>, asynchronous: bool) -> Result<L<'a>> {
    let ctx = context(s)?;
    let get = s.get(c"provider")?;
    if !ctx.optional(c"attemptScoped")?.truthy()? {
        return get.call_plain(&[app, id]);
    }
    let protocol = s.get(c"protocol")?;
    let provider = guard::clean(id)?;
    let role = if eq(protocol, "claude")? && !provider.equals(ctx.get(c"mainProviderId")?)? {
        text(s, "sub")?
    } else {
        ctx.get(c"role")?
    };
    let input = fields(
        s,
        &[
            ("protocol", protocol),
            ("sessionId", ctx.get(c"sessionId")?),
            ("providerId", provider),
            ("role", role),
        ],
    )?;
    let owner = copy(
        s,
        &[("ctx", ctx), ("app", app), ("id", id), ("input", input)],
    )?;
    let auth = s.get(c"authorize")?;
    if asynchronous {
        let result = async_result(s, || {
            or(s.get(c"options")?.get(c"authorizeProxyRequestAsync")?, auth)?.call_plain(&[input])
        })?;
        then(recover(result, owner, |s, _| null(s))?, owner, |s, a| {
            admit(s, a[0])
        })
    } else {
        let decision = s.catch(|| auth.call_plain(&[input]))?.unwrap_or(null(s)?);
        admit(owner, decision)
    }
}
fn admit<'a>(s: L<'a>, decision: L<'a>) -> Result<L<'a>> {
    let ctx = s.get(c"ctx")?;
    let input = s.get(c"input")?;
    if !decision.optional(c"ok")?.is_true()? {
        let reason = or(
            guard::clean(decision.optional(c"code")?)?,
            text(s, "attempt_not_active")?,
        )?;
        let detail = copy(input, &[("reason", reason)])?;
        return Err(root(s)?
            .get(c"AdmissionError")?
            .construct(&[detail])?
            .throw_error());
    }
    let attempt = decision.get(c"attempt")?;
    let role = input.get(c"role")?;
    ctx.set(c"attempt", attempt)?;
    ctx.set(c"providerId", input.get(c"providerId")?)?;
    ctx.set(c"role", role)?;
    let watch = ctx.get(c"stall")?;
    if !watch.nullish()? {
        let main = eq(role, "main")?;
        call(
            watch,
            c"arm",
            &[if main {
                attempt
            } else {
                copy(attempt, &[("requestDeadlineAt", null(s)?)])?
            }],
        )?;
        if !main {
            call(watch, c"isolateRetryBudget", &[])?;
        }
    }
    s.get(c"provider")?
        .call_plain(&[s.get(c"app")?, s.get(c"id")?])
}

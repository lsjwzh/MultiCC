//! Attribute proxy-side callbacks before any data leaves the session boundary.
use crate::host_api::*;
use napi_derive::napi;
use std::ffi::CStr;

fn port<'a>(s: L<'a>, key: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    s.get(c"ports")?.get(key)?.call_plain(args)
}
fn cli<'a>(s: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let resolve = s.get(c"resolveCli")?;
    if callable(resolve)? {
        if let Some(v) = s.catch(|| resolve.call_plain(&[id]))? {
            return Ok(v);
        }
    }
    null(s)
}
fn int(v: L<'_>, min: f64) -> Result<bool> {
    Ok(v.number_value()?
        .is_some_and(|n| n >= min && n <= 9_007_199_254_740_991. && n.fract() == 0.))
}
fn identity(o: L<'_>) -> Result<Option<L<'_>>> {
    if !o.truthy()? {
        return Ok(None);
    }
    let id = fields(o, &[("providerRouteScope", text(o, "attempt")?)])?;
    for key in [
        c"runtimeEpoch",
        c"turnId",
        c"decisionId",
        c"routeAttemptId",
        c"routeGeneration",
        c"attemptNo",
        c"providerId",
        c"providerRevision",
    ] {
        id.set(key, o.get(key)?)?;
    }
    for key in [
        c"runtimeEpoch",
        c"turnId",
        c"decisionId",
        c"routeAttemptId",
        c"providerId",
        c"providerRevision",
    ] {
        if !id.get(key)?.truthy()? {
            return Ok(None);
        }
    }
    if !int(id.get(c"routeGeneration")?, 1.)? || !int(id.get(c"attemptNo")?, 1.)? {
        return Ok(None);
    }
    Ok(Some(id))
}
fn audit<'a>(s: L<'a>, ctx: L<'a>, code: L<'a>) -> Result<()> {
    let cb = s.get(c"audit")?;
    if !callable(cb)? {
        return Ok(());
    }
    let runtime = s.get(c"attemptRuntime")?;
    let raw = ctx.optional(c"sessionId")?;
    let raw = if raw.truthy()? {
        string(raw)?
    } else {
        text(s, "")?
    };
    let id = if runtime.truthy()? && callable(runtime.get(c"resolveProxySessionId")?)? {
        fallback(
            call(runtime, c"resolveProxySessionId", &[raw])?,
            V::from(""),
        )?
    } else {
        raw
    };
    let optional = |key: &CStr| -> Result<L<'a>> {
        let v = ctx.optional(key)?;
        if v.truthy()? {
            string(v)
        } else {
            null(s)
        }
    };
    let event = fields(
        s,
        &[
            ("type", text(s, "proxy_part_delta_dropped")?),
            ("code", code),
            ("role", optional(c"role")?),
            ("providerId", optional(c"providerId")?),
        ],
    )?;
    call(s.global()?.get(c"Object")?, c"freeze", &[event])?;
    cb.call_plain(&[id, event])?;
    Ok(())
}
fn emit<'a>(s: L<'a>, id: L<'a>, event: L<'a>) -> Result<()> {
    s.get(c"broadcast")?.call_plain(&[id, event])?;
    Ok(())
}
fn lower(v: L<'_>) -> Result<L<'_>> {
    call(string(v)?, c"toLowerCase", &[])
}
fn delta<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<()> {
    let delta = a[0];
    let ctx = a[1];
    let id = ctx.optional(c"sessionId")?;
    if !delta.truthy()? || !id.truthy()? {
        return Ok(());
    }
    let safe = port(s, c"redactProviderRouteCapability", &[delta])?;
    let rt = s.get(c"attemptRuntime")?;
    let event = |id, delta| {
        fields(
            s,
            &[
                ("type", text(s, "part_delta")?),
                ("sessionId", id),
                ("role", ctx.get(c"role")?),
                ("model", fallback(ctx.get(c"model")?, V::Null)?),
                ("delta", delta),
            ],
        )
    };
    if !rt.truthy()? {
        return emit(s, id, event(id, safe)?);
    }
    if !lower(fallback(ctx.get(c"role")?, V::from(""))?)?.is_string("main")? {
        return audit(s, ctx, text(s, "non_main_role")?);
    }
    let Some(observed) = s.catch(|| call(rt, c"observeProxyDelta", &[safe, ctx]))? else {
        return audit(s, ctx, text(s, "attempt_runtime_error")?);
    };
    if !observed.truthy()? || !observed.get(c"accepted")?.is_true()? {
        return audit(
            s,
            ctx,
            fallback(
                observed.optional(c"code")?,
                V::from("proxy_attempt_unbound"),
            )?,
        );
    }
    let session = observed.get(c"sessionId")?;
    let cli = cli(s, session)?;
    if cli.is_string("claude-exp")? || cli.is_string("codex-exp")? {
        return audit(s, ctx, text(s, "native_delta_authoritative")?);
    }
    let Some(ident) = identity(observed)? else {
        return audit(s, ctx, text(s, "attempt_identity_incomplete")?);
    };
    let scrubbed = call(
        rt,
        c"scrubAttemptEvent",
        &[
            observed,
            fields(s, &[("type", text(s, "part_delta")?), ("delta", safe)])?,
        ],
    )?;
    let out = event(session, scrubbed.get(c"delta")?)?;
    out.spread_from(ident)?;
    emit(s, session, out)
}
fn quota<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<()> {
    let info = a[0];
    let mut id = info.optional(c"sessionId")?;
    if !id.truthy()? {
        return Ok(());
    }
    let dto = info.get(c"rateLimitInfo")?;
    if !dto.truthy()? {
        return Ok(());
    }
    let mut provider = fallback(info.get(c"providerId")?, V::Null)?;
    let mut role = info.get(c"role")?;
    if !role.truthy()? {
        role = fallback(info.get(c"roleKind")?, V::from("main"))?;
    }
    let role = lower(role)?;
    let main = role.is_string("main")?;
    let rt = s.get(c"attemptRuntime")?;
    let mut ident = None;
    if rt.truthy()? {
        let req = spread(info)?;
        req.set(c"roleKind", role)?;
        let attributed = call(rt, c"attributeProxyUsage", &[req])?;
        if main {
            if attributed.truthy()? && attributed.get(c"routeAttribution")?.is_string("exact")? {
                ident = identity(attributed)?;
            }
            if ident.is_none() {
                return audit(s, info, text(s, "rate_limit_attempt_unbound")?);
            }
        } else if !attributed.truthy()? || !attributed.get(c"producerBound")?.is_true()? {
            return audit(s, info, text(s, "rate_limit_producer_unbound")?);
        }
        id = attributed.get(c"sessionId")?;
        let p = attributed.get(c"providerId")?;
        if p.truthy()? {
            provider = p;
        }
    }
    let record = s.get(c"recordLimit")?;
    if record.truthy()? {
        ignored(s, || record.call_plain(&[id, dto, provider]))?;
    }
    if !main && rt.truthy()? {
        return Ok(());
    }
    let normalized = port(
        s,
        c"normalizeWindowEvent",
        &[dto, call(s.global()?.get(c"Date")?, c"now", &[])?],
    )?;
    let mut bar = null(s)?;
    if normalized.truthy()? {
        bar = if normalized.get(c"provider")?.is_string("claude")? {
            port(s, c"rememberClaudeLive", &[id, normalized])?;
            port(s, c"renderClaudeBar", &[id])?
        } else {
            port(s, c"windowEventBar", &[normalized])?
        };
        if bar.truthy()? && cli(s, id)?.is_string("opencode")? {
            bar = port(
                s,
                c"labelRoutedProvider",
                &[bar, normalized.get(c"provider")?],
            )?;
        }
    }
    let out = fields(
        s,
        &[("type", text(s, "rate_limit_event")?), ("sessionId", id)],
    )?;
    if provider.truthy()? {
        out.set(c"providerId", string(provider)?)?;
    }
    out.set(c"rate_limit_info", dto)?;
    out.set(c"bar", bar)?;
    if let Some(i) = ident {
        out.spread_from(i)?;
    }
    emit(s, id, out)
}
fn metrics<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<()> {
    let m = a[0];
    let ctx = a[1];
    let rt = s.get(c"attemptRuntime")?;
    if !m.truthy()?
        || !ctx.optional(c"sessionId")?.truthy()?
        || !rt.truthy()?
        || !lower(fallback(ctx.get(c"role")?, V::from(""))?)?.is_string("main")?
    {
        return Ok(());
    }
    let bound = call(rt, c"boundProxyAttempt", &[ctx])?;
    let Some(ident) = identity(bound)? else {
        return Ok(());
    };
    let id = m.get(c"requestId")?;
    let Some(v) = id.string()? else {
        return Ok(());
    };
    let raw = v.to_string_lossy();
    if raw.len() != 36
        || !raw
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b) || b == b'-')
    {
        return Ok(());
    }
    let session = bound.get(c"sessionId")?;
    let out = fields(
        s,
        &[
            ("type", text(s, "provider_transport_metrics")?),
            ("sessionId", session),
        ],
    )?;
    out.spread_from(ident)?;
    out.set(c"requestId", id)?;
    for (key, min) in [
        (c"attempt", 1.),
        (c"bytes", 0.),
        (c"elapsedMs", 0.),
        (c"headersMs", 0.),
    ] {
        let n = m.get(key)?;
        if !int(n, min)? {
            return Ok(());
        }
        out.set(key, n)?;
    }
    out.set(c"done", flag(s, m.get(c"done")?.is_true()?)?)?;
    emit(s, session, out)
}
fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let s = pick(
        default_object(a[1])?,
        &[c"resolveCli", c"recordLimit", c"attemptRuntime", c"audit"],
    )?;
    s.set(c"ports", p)?;
    s.set(c"broadcast", a[0])?;
    methods(
        s,
        &[
            ("onDelta", 2, |s, a| {
                s.catch(|| delta(s, a))?;
                undef(s)
            }),
            ("onRateLimit", 1, |s, a| {
                s.catch(|| quota(s, a))?;
                undef(s)
            }),
            ("onTransportMetrics", 2, |s, a| {
                s.catch(|| metrics(s, a))?;
                undef(s)
            }),
        ],
    )
}

fn create_host<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let host = a[0];
    let resolve = function(host.get(c"records")?, "resolveCli", 1, 1, |records, a| {
        let record = call(records, c"get", a)?;
        if record.truthy()? {
            record.get(c"cli")
        } else {
            undef(records)
        }
    })?;
    let audit = function(host.get(c"journal")?, "audit", 2, 2, |journal, a| {
        call(journal, c"note", a)
    })?;
    let options = fields(
        p,
        &[
            ("resolveCli", resolve),
            (
                "recordLimit",
                host.get(c"limitRecorder")?.get(c"recordSession")?,
            ),
            ("attemptRuntime", host.get(c"attemptRuntime")?),
            ("audit", audit),
        ],
    )?;
    let callbacks = create(p, &mut [host.get(c"broadcast")?, options])?;
    callbacks.set(
        c"onRejected",
        function(host.get(c"logger")?, "onRejected", 1, 1, |logger, a| {
            call(
                logger,
                c"warn",
                &[text(logger, "provider_proxy_route_rejected")?, a[0]],
            )
        })?,
    )?;
    Ok(callbacks)
}

#[napi]
pub fn proxy_broadcast_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(defaulted_methods(
        L::new(&env, ports),
        &[
            ("createProxyBroadcasters", 1, 2, create),
            ("createHostProxyBroadcasters", 1, 1, create_host),
        ],
    )?
    .raw())
}

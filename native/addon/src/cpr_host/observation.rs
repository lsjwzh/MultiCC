use super::*;
pub(super) fn activity<'a>(p: L<'a>, phase: L<'a>, extra: L<'a>) -> Result<L<'a>> {
    let context = p.get(c"context")?;
    if context.optional(c"sessionId")?.truthy()? {
        let event = pick(
            context,
            &[c"sessionId", c"role", c"providerId", c"providerName"],
        )?;
        event.set(c"phase", phase)?;
        event.set(c"at", date_now(p)?)?;
        event.spread_from(extra)?;
        safe(p, opt(p)?.get(c"onActivity")?, &[event])?;
    }
    undef(p)
}
pub(super) fn settle<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let ctx = p.get(c"context")?;
    if p.get(c"terminal")?.truthy()? || !ctx.truthy()? {
        return undef(p);
    }
    p.set(c"terminal", flag(p, true)?)?;
    let opts = opt(p)?;
    if ctx.get(c"sessionId")?.truthy()? {
        let usage = with_default(a[2], null(p)?)?;
        let event = copy(ctx, &[("eventId", call(root(p)?, c"randomUUID", &[])?)])?;
        for (k, v) in [
            (c"usage", usage),
            (c"status", a[0]),
            (c"statusCode", a[3]),
            (c"errorCode", a[1]),
        ] {
            event.set(k, v)?
        }
        for (k, v) in [(c"rejection", a[4]), (c"errorDetail", a[5])] {
            if v.truthy()? {
                event.set(k, v)?
            }
        }
        event.set(
            c"latencyMs",
            num(p, date_now(p)?.number()? - p.get(c"started")?.number()?)?,
        )?;
        event.set(
            c"coverage",
            text(
                p,
                if usage.truthy()? {
                    "observed"
                } else {
                    "unobservable"
                },
            )?,
        )?;
        event.set(c"source", text(p, "exact")?)?;
        safe(p, opts.get(c"onUsageEvent")?, &[event])?;
        if usage.truthy()? {
            safe(
                p,
                or(opts.get(c"onUsage")?, opts.get(c"usageSink")?)?,
                &[event],
            )?;
        }
    }
    activity(p, text(p, "end")?, fields(p, &[("status", a[0])])?)
}
pub(super) fn chunk<'a>(p: L<'a>, meta: L<'a>, transport: L<'a>, data: L<'a>) -> Result<L<'a>> {
    let o = opt(p)?;
    let ctx = p.get(c"context")?;
    let metrics = meta.get(c"transportMetrics")?;
    if metrics.truthy()? {
        safe(
            p,
            o.get(c"onTransportMetrics")?,
            &[
                copy(
                    metrics,
                    &[
                        ("requestId", transport),
                        ("done", flag(p, meta.get(c"done")?.is_true()?)?),
                    ],
                )?,
                ctx,
            ],
        )?;
    }
    let events = meta.get(c"events")?;
    for i in 0..length(events)? {
        safe(p, o.get(c"onDelta")?, &[events.element(i)?, ctx])?;
    }
    if data.truthy()? && !p.get(c"firstByte")?.truthy()? {
        p.set(c"firstByte", flag(p, true)?)?;
        return flag(p, true);
    }
    flag(p, false)
}
pub(super) fn upstream_error<'a>(p: L<'a>, e: L<'a>, plan: L<'a>) -> Result<L<'a>> {
    let message = e.get(c"message")?;
    let msg = s(or(message, text(p, "")?)?)?;
    let prefix = msg.split(": ").next().unwrap_or("");
    let transport = matches!(
        prefix,
        "UPSTREAM_CONNECT_FAILED"
            | "UPSTREAM_STREAM_FAILED"
            | "UPSTREAM_HEADERS_TIMEOUT"
            | "UPSTREAM_ERROR_TIMEOUT"
            | "MODEL_CONNECT_TIMEOUT"
    );
    let timeout = matches!(
        msg.as_str(),
        "model_request_deadline" | "stream_idle_timeout" | "response_stalled_before_response"
    );
    let code = if timeout || msg == "CLIENT_DISCONNECTED" {
        msg.as_str()
    } else if prefix == "MODEL_CONNECT_TIMEOUT" {
        "model_connect_timeout"
    } else if transport {
        prefix
    } else if eq(e.get(c"code")?, "RUST_CPR_EGRESS_UNSUPPORTED")? {
        "RUST_CPR_EGRESS_UNSUPPORTED"
    } else {
        "RUST_CPR_REQUEST_FAILED"
    };
    let mut detail = if transport {
        string(message)?
    } else {
        or(e.get(c"safeCprMessage")?, undef(p)?)?
    };
    if !detail.truthy()?
        && matches!(
            code,
            "RUST_CPR_REQUEST_FAILED" | "RUST_CPR_EGRESS_UNSUPPORTED"
        )
        && plan.truthy()?
        && callable(native(p)?.get(c"cprSanitizeDiagnostic")?)?
    {
        detail = p
            .catch(|| {
                call(
                    native(p)?,
                    c"cprSanitizeDiagnostic",
                    &[
                        stringify(copy(plan, &[("body", text(p, "")?)])?)?,
                        slice(string(or(message, text(p, "")?)?)?, 0., Some(4096.))?,
                        text(p, code)?,
                    ],
                )
            })?
            .unwrap_or(detail);
    }
    let status = e.get(c"statusCode")?;
    let status = if (400.0..600.0).contains(&status.number()?) {
        status
    } else {
        num(p, 502.)?
    };
    let reason = or(
        detail,
        or(
            e.get(c"safeCprMessage")?,
            text(
                p,
                if code == "RUST_CPR_REQUEST_FAILED" {
                    "Rust CPR 请求失败，请检查供应商配置"
                } else {
                    "Rust CPR 上游请求失败"
                },
            )?,
        )?,
    )?;
    let body = fields(
        p,
        &[(
            "error",
            fields(p, &[("type", text(p, code)?), ("message", reason)])?,
        )],
    )?;
    fields(
        p,
        &[
            ("timeout", flag(p, timeout)?),
            ("code", text(p, code)?),
            ("detail", detail),
            ("status", status),
            ("body", body),
        ],
    )
}

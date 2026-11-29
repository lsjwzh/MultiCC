use super::*;
fn provider(o: L<'_>) -> Result<L<'_>> {
    text(
        o,
        if o.get(c"config")?.get(c"protocol")?.is_string("openai")? {
            "aux-openai"
        } else {
            "aux-anthropic"
        },
    )
}
pub(super) fn broadcast<'a>(o: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let queue = q(o)?;
    let health = queue.get(c"health")?;
    call(
        queue,
        c"broadcast",
        &[fields(
            o,
            &[
                ("type", text(o, "aux_health")?),
                ("health", spread(health)?),
            ],
        )?],
    )?;
    o.catch(|| {
        let hook = d(o)?.get(c"onHealthChange")?;
        if hook.truthy()? {
            hook.call_plain(&[spread(health)?])?;
        }
        undef(o)
    })?;
    undef(o)
}
pub(super) fn fail<'a>(o: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let public = safe(root(o)?, a[0], text(o, "aux failed")?)?;
    let detail = if object(a[0])? && !a[0].nullish()? {
        a[0]
    } else {
        obj(o)?
    };
    let r = detail.get(c"response")?;
    let response = if object(r)? && !r.nullish()? {
        r
    } else {
        obj(o)?
    };
    let mut retry = detail.get(c"retryAfter")?;
    if !retry.truthy()? {
        let h = response.get(c"headers")?;
        retry = if callable(h.optional(c"get")?)? {
            call(h, c"get", &[text(o, "retry-after")?])?
        } else {
            null(o)?
        };
    }
    let mut http = detail.get(c"httpStatus")?;
    for (v, key) in [
        (detail, c"statusCode"),
        (detail, c"status"),
        (response, c"statusCode"),
        (response, c"status"),
    ] {
        if !http.truthy()? {
            http = v.get(key)?;
        }
    }
    let mut code = detail.get(c"code")?;
    if !code.truthy()? {
        code = detail.get(c"type")?
    }
    if !code.truthy()? {
        code = response.get(c"code")?
    }
    let prov = provider(o)?;
    let source = text(o, "aux_http")?;
    let problem = fields(
        o,
        &[
            ("source", source),
            ("provider", prov),
            ("code", code),
            ("httpStatus", http),
            ("retryAfterMs", detail.get(c"retryAfterMs")?),
            ("retryAfter", retry),
            ("message", public),
        ],
    )?;
    let policy = fields(
        o,
        &[
            ("provider", prov),
            ("source", source),
            ("phase", text(o, "before_first_token")?),
            ("partialOutput", flag(o, false)?),
            ("sideEffects", flag(o, false)?),
            (
                "idempotencyKey",
                cat(
                    o,
                    &[
                        text(o, "aux:")?,
                        or(a[1].optional(c"id")?, text(o, "unknown")?)?,
                    ],
                )?,
            ),
        ],
    )?;
    let decision = d(o)?
        .get(c"recordApiError")?
        .call_plain(&[problem, policy])?;
    let queue = q(o)?;
    let h = queue.get(c"health")?;
    let count = add_number(or(h.get(c"consecutiveFails")?, num(o, 0.)?)?, 1.)?;
    h.set(c"consecutiveFails", count)?;
    h.set(c"lastFailAt", date_now(o)?)?;
    h.set(c"lastFailMsg", slice(public, 0., Some(200.))?)?;
    let action = decision.optional(c"action")?;
    let at = decision.optional(c"retryAt")?;
    h.set(
        c"retryable",
        flag(
            o,
            !decision.truthy()?
                || action.is_string("retry")?
                || (action.is_string("wait_reset")? && at.truthy()?),
        )?,
    )?;
    h.set(
        c"category",
        or(
            decision.optional(c"error")?.optional(c"category")?,
            text(o, "unknown")?,
        )?,
    )?;
    h.set(c"action", or(action, text(o, "fail_fast")?)?)?;
    h.set(c"retryAt", or(at, null(o)?)?)?;
    if (!action.is_string("retry")? || count.number()? >= 3.) && !h.get(c"unhealthy")?.truthy()? {
        h.set(c"unhealthy", flag(o, true)?)?;
        h.set(c"sinceAt", date_now(o)?)?;
        call(
            o.get(c"logger")?,
            c"error",
            &[
                text(o, "[multicc/aux] unavailable")?,
                pick(h, &[c"category", c"retryable", c"consecutiveFails"])?,
            ],
        )?;
        call(queue, c"broadcastHealth", &[])?;
    }
    fields(
        o,
        &[
            ("health", h),
            ("decision", decision),
            ("publicMessage", public),
        ],
    )
}
pub(super) fn success<'a>(o: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let queue = q(o)?;
    let h = queue.get(c"health")?;
    if h.get(c"consecutiveFails")?.truthy()? || h.get(c"unhealthy")?.truthy()? {
        h.set(c"consecutiveFails", num(o, 0.)?)?;
        h.set(c"retryable", flag(o, true)?)?;
        for k in [c"category", c"action", c"retryAt"] {
            h.set(k, null(o)?)?
        }
        if h.get(c"unhealthy")?.truthy()? {
            h.set(c"unhealthy", flag(o, false)?)?;
            h.set(c"sinceAt", null(o)?)?;
            call(
                o.get(c"logger")?,
                c"log",
                &[text(o, "[multicc/aux] recovered: healthy again")?],
            )?;
            call(queue, c"broadcastHealth", &[])?;
        }
    }
    d(o)?
        .get(c"recordApiSuccess")?
        .call_plain(&[provider(o)?])?;
    Ok(h)
}

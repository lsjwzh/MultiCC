//! Webhook privacy, signing, bounded payload and retry policy.
use super::{actions, util::*};
pub(super) fn private<'a>(p: L<'a>, address: L<'a>) -> Result<bool> {
    let net = root(p)?.get(c"net")?;
    if call(net, c"isIPv4", &[address])?.truthy()? {
        let parts = call(address, c"split", &[text(p, ".")?])?;
        let a = parts.element(0)?.number()?;
        let b = parts.element(1)?.number()?;
        return Ok(a == 0.
            || a == 10.
            || a == 127.
            || a == 169. && b == 254.
            || a == 172. && (16. ..=31.).contains(&b)
            || a == 192. && b == 168.
            || a == 100. && (64. ..=127.).contains(&b));
    }
    if call(net, c"isIPv6", &[address])?.truthy()? {
        let lower = call(address, c"toLowerCase", &[])?;
        if eq(lower, "::1")? || eq(lower, "::")? {
            return Ok(true);
        }
        if call(lower, c"startsWith", &[text(p, "::ffff:")?])?.truthy()? {
            return private(p, slice(lower, 7., None)?);
        }
        return matches(lower, r"^f[cd]|^fe[89ab]");
    }
    Ok(true)
}
pub(super) fn body<'a>(event: L<'a>, include: L<'a>) -> Result<L<'a>> {
    let data = event.get(c"data")?;
    let selected = obj(event)?;
    selected.set(c"taskId", or(data.get(c"taskId")?, null(event)?)?)?;
    selected.set(
        c"goal",
        slice(
            string(or(data.get(c"goal")?, text(event, "")?)?)?,
            0.,
            Some(120.),
        )?,
    )?;
    for key in [
        c"phase",
        c"classifyState",
        c"goalState",
        c"from",
        c"to",
        c"source",
    ] {
        selected.set(key, or(data.get(key)?, null(event)?)?)?;
    }
    selected.set(
        c"cancelled",
        flag(event, data.get(c"cancelled")?.is_true()?)?,
    )?;
    selected.set(
        c"errorCategory",
        or(data.get(c"errorCategory")?, null(event)?)?,
    )?;
    if include.truthy()? {
        for key in [c"conclusion", c"summary"] {
            selected.set(key, or(data.get(key)?, text(event, "")?)?)?;
        }
    }
    let out = pick(
        event,
        &[c"eventId", c"seq", c"ts", c"type", c"sessionId", c"dirId"],
    )?;
    out.set(c"data", selected)?;
    slice(stringify(out)?, 0., Some(16384.))
}
pub(super) fn sign<'a>(p: L<'a>, secret: L<'a>, body: L<'a>, timestamp: L<'a>) -> Result<L<'a>> {
    let h = call(
        root(p)?.get(c"crypto")?,
        c"createHmac",
        &[text(p, "sha256")?, secret],
    )?;
    let hash = call(
        call(h, c"update", &[cat(p, &[timestamp, text(p, ".")?, body])?])?,
        c"digest",
        &[text(p, "hex")?],
    )?;
    cat(p, &[text(p, "sha256=")?, hash])
}
fn blocked(p: L<'_>) -> Result<L<'_>> {
    let ctx = p.get(c"ctx")?;
    let host = replace(p.get(c"url")?.get(c"hostname")?, r"^\[|\]$", "g", "")?;
    if ctx.get(c"allowPrivateWebhooks")?.truthy()? {
        return null(p);
    }
    let error = text(p, "private address blocked")?;
    if call(root(p)?.get(c"net")?, c"isIP", &[host])?.truthy()? {
        return if private(p, host)? {
            Ok(error)
        } else {
            null(p)
        };
    }
    if eq(host, "localhost")?
        || call(host, c"endsWith", &[text(p, ".localhost")?])?.truthy()?
        || call(host, c"endsWith", &[text(p, ".local")?])?.truthy()?
    {
        return Ok(error);
    }
    then(call(ctx, c"lookup", &[host])?, p, |p, a| {
        if length(a[0])? == 0 {
            return text(p, "private address blocked");
        }
        for i in 0..length(a[0])? {
            let entry = a[0].element(i)?;
            if private(p, or(entry.get(c"address")?, entry)?)? {
                return text(p, "private address blocked");
            }
        }
        null(p)
    })
}
pub(super) fn run<'a>(p: L<'a>, event: L<'a>, rule: L<'a>, ctx: L<'a>) -> Result<L<'a>> {
    let state = fields(
        p,
        &[
            ("ports", root(p)?),
            ("event", event),
            ("action", rule.get(c"action")?),
            ("ctx", ctx),
            (
                "url",
                p.global()?
                    .get(c"URL")?
                    .construct(&[rule.get(c"action")?.get(c"url")?])?,
            ),
        ],
    )?;
    then(async_result(state, || blocked(state))?, state, |p, a| {
        if a[0].truthy()? {
            return fields(p, &[("ok", flag(p, false)?), ("error", a[0])]);
        }
        let event = p.get(c"event")?;
        let action = p.get(c"action")?;
        let ctx = p.get(c"ctx")?;
        let body = body(
            event,
            flag(p, action.get(c"includeConclusion")?.is_true()?)?,
        )?;
        let timestamp = string(num(p, (call(ctx, c"now", &[])?.number()? / 1000.).floor())?)?;
        let headers = fields(
            p,
            &[
                ("Content-Type", text(p, "application/json")?),
                ("X-Multicc-Event", event.get(c"type")?),
                ("X-Multicc-Event-Id", event.get(c"eventId")?),
                ("X-Multicc-Timestamp", timestamp),
            ],
        )?;
        if action.get(c"secretName")?.truthy()? {
            let secret = call(
                ctx,
                c"resolveSecret",
                &[
                    action.get(c"secretName")?,
                    fields(p, &[("sessionId", event.get(c"sessionId")?)])?,
                ],
            )?;
            if !secret.truthy()? {
                return actions::result(p, false, Some("webhook secret not found"));
            }
            headers.set_key(
                text(p, "X-Multicc-Signature")?,
                sign(p, secret, body, timestamp)?,
            )?;
        }
        p.set(c"body", body)?;
        p.set(c"headers", headers)?;
        p.set(c"attempt", num(p, 1.)?)?;
        p.set(c"lastError", text(p, "webhook failed")?)?;
        attempt(p)
    })
}
fn attempt(p: L<'_>) -> Result<L<'_>> {
    let request = async_result(p, || {
        call(
            p.get(c"ctx")?,
            c"httpPost",
            &[
                p.get(c"url")?,
                p.get(c"headers")?,
                p.get(c"body")?,
                num(p, 5000.)?,
            ],
        )
    })?;
    let handled = then(request, p, |p, a| {
        let status = a[0];
        let n = status.number()?;
        if n >= 200. && n < 300. {
            return fields(
                p,
                &[(
                    "result",
                    fields(
                        p,
                        &[
                            ("ok", flag(p, true)?),
                            ("status", status),
                            ("attempt", p.get(c"attempt")?),
                        ],
                    )?,
                )],
            );
        }
        p.set(c"lastError", cat(p, &[text(p, "http ")?, status])?)?;
        fields(
            p,
            &[(
                "stop",
                flag(p, n >= 400. && n < 500. && !status.is_number(429.)?)?,
            )],
        )
    })?;
    let caught = recover(handled, p, |p, a| {
        let error = if a[0].truthy()? {
            a[0].get(c"code")?
        } else {
            a[0]
        };
        p.set(
            c"lastError",
            slice(
                string(or(error, text(p, "request failed")?)?)?,
                0.,
                Some(40.),
            )?,
        )?;
        obj(p)
    })?;
    then(caught, p, |p, a| {
        if a[0].get(c"result")?.truthy()? {
            return a[0].get(c"result");
        }
        let count = p.get(c"attempt")?.number()?;
        if a[0].get(c"stop")?.truthy()? || count >= 3. {
            return fields(
                p,
                &[("ok", flag(p, false)?), ("error", p.get(c"lastError")?)],
            );
        }
        then(
            call(p.get(c"ctx")?, c"sleep", &[num(p, 500. * count)?])?,
            p,
            |p, _| {
                p.set(c"attempt", num(p, p.get(c"attempt")?.number()? + 1.)?)?;
                attempt(p)
            },
        )
    })
}

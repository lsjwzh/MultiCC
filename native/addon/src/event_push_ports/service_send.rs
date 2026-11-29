//! Delivery accounting and endpoint health are updated from completed attempts.
use super::{runtime::increment, service, util::*};
fn stats(
    p: L<'_>,
    subscribers: f64,
    delivered: f64,
    failed: f64,
    stale: f64,
    remaining: f64,
) -> Result<L<'_>> {
    fields(
        p,
        &[
            ("subscriberCount", num(p, subscribers)?),
            ("deliveryCount", num(p, delivered)?),
            ("failureCount", num(p, failed)?),
            ("staleCount", num(p, stale)?),
            ("remainingSubscriberCount", num(p, remaining)?),
        ],
    )?
    .freeze()
}
pub(super) fn send<'a>(p: L<'a>, payload: L<'a>) -> Result<L<'a>> {
    let entries = list(call(p.get(c"subscriptions")?, c"entries", &[])?)?;
    let count = length(entries)?;
    if count == 0 {
        return stats(p, 0., 0., 0., 0., 0.);
    }
    let promises = array(p)?;
    for i in 0..count {
        let row = entries.element(i)?;
        let endpoint = row.element(0)?;
        let sub = row.element(1)?;
        let pending = async_result(p, || {
            call(
                p.get(c"webpush")?,
                c"sendNotification",
                &[sub, stringify(service::resolve(payload, sub)?)?],
            )
        })?;
        let context = fields(p, &[("endpoint", endpoint)])?;
        let done = then(pending, context, |p, _| {
            fields(
                p,
                &[("endpoint", p.get(c"endpoint")?), ("ok", flag(p, true)?)],
            )
        })?;
        push(
            promises,
            recover(done, context, |p, a| {
                fields(
                    p,
                    &[
                        ("endpoint", p.get(c"endpoint")?),
                        ("ok", flag(p, false)?),
                        (
                            "statusCode",
                            if a[0].truthy()? {
                                a[0].get(c"statusCode")?
                            } else {
                                a[0]
                            },
                        ),
                        (
                            "message",
                            if a[0].truthy()? {
                                a[0].get(c"message")?
                            } else {
                                a[0]
                            },
                        ),
                    ],
                )
            })?,
        )?;
    }
    let frame = fields(p, &[("state", p), ("count", num(p, count as f64)?)])?;
    then(all(promises)?, frame, |f, a| {
        let p = f.get(c"state")?;
        let stale = array(p)?;
        let mut delivery = 0.;
        let mut failure = 0.;
        let stats = p.get(c"globalStats")?;
        for i in 0..length(a[0])? {
            let v = a[0].element(i)?;
            let h = service::entry(p, v.get(c"endpoint")?)?;
            increment(stats, c"totalSent")?;
            if v.get(c"ok")?.truthy()? {
                delivery += 1.;
                increment(h, c"successCount")?;
                h.set(c"lastSuccessTime", date_now(p)?)?;
                h.set(c"consecutiveFails", num(p, 0.)?)?;
                increment(stats, c"totalSuccess")?;
            } else {
                failure += 1.;
                increment(h, c"failCount")?;
                h.set(c"lastFailTime", date_now(p)?)?;
                h.set(
                    c"lastFailReason",
                    or(
                        v.get(c"message")?,
                        cat(p, &[text(p, "HTTP ")?, v.get(c"statusCode")?])?,
                    )?,
                )?;
                increment(h, c"consecutiveFails")?;
                increment(stats, c"totalFail")?;
                if v.get(c"statusCode")?.is_number(404.)?
                    || v.get(c"statusCode")?.is_number(410.)?
                {
                    push(stale, v.get(c"endpoint")?)?;
                }
                call(
                    p.global()?.get(c"console")?,
                    c"error",
                    &[cat(
                        p,
                        &[
                            text(p, "[multicc/push] Send failed for ")?,
                            slice(v.get(c"endpoint")?, 0., Some(40.))?,
                            text(p, "... (")?,
                            or(v.get(c"statusCode")?, v.get(c"message")?)?,
                            text(p, ")")?,
                        ],
                    )?],
                )?;
            }
        }
        if length(stale)? > 0 {
            stale.for_each(|ep| {
                delete(p.get(c"subscriptions")?, ep)?;
                delete(p.get(c"healthStats")?, ep)?;
                Ok(())
            })?;
            p.catch(|| {
                service::save(p)?;
                call(
                    p.global()?.get(c"console")?,
                    c"log",
                    &[cat(
                        p,
                        &[
                            text(p, "[multicc/push] Cleaned ")?,
                            num(p, length(stale)? as f64)?,
                            text(p, " expired subscription(s)")?,
                        ],
                    )?],
                )
            })?;
        }
        self::stats(
            p,
            f.get(c"count")?.number()?,
            delivery,
            failure,
            length(stale)? as f64,
            size(p.get(c"subscriptions")?)?,
        )
    })
}
fn bark_result(p: L<'_>, ok: bool) -> Result<L<'_>> {
    fields(
        p,
        &[
            ("ok", flag(p, ok)?),
            ("accepted", num(p, 0.)?),
            ("results", array(p)?),
        ],
    )
}
pub(super) fn bark<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let pending = async_result(p, || {
        if !call(p.get(c"barkDevices")?, c"hasEnabled", &[])?.truthy()? {
            return bark_result(p, true);
        }
        p.get(c"barkHealth")?.set(c"lastSendTime", date_now(p)?)?;
        then(call(p.get(c"barkDevices")?, c"send", a)?, p, |p, a| {
            let h = p.get(c"barkHealth")?;
            h.set(c"lastSuccess", a[0].get(c"ok")?)?;
            h.set(
                c"lastError",
                text(
                    p,
                    if a[0].get(c"ok")?.truthy()? {
                        ""
                    } else {
                        "delivery_error"
                    },
                )?,
            )?;
            Ok(a[0])
        })
    })?;
    recover(pending, p, |p, _| {
        p.get(c"barkHealth")?.set(c"lastSuccess", flag(p, false)?)?;
        p.get(c"barkHealth")?
            .set(c"lastError", text(p, "storage_error")?)?;
        bark_result(p, false)
    })
}
pub(super) fn webhook<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    if !p.get(c"cfg")?.get(c"WEBHOOK_URL")?.truthy()? {
        return undef(p);
    }
    p.get(c"webhookHealth")?
        .set(c"lastSendTime", date_now(p)?)?;
    let data = stringify(a[0])?;
    let url = p
        .global()?
        .get(c"URL")?
        .construct(&[p.get(c"cfg")?.get(c"WEBHOOK_URL")?])?;
    let transport = root(p)?.get(if eq(url.get(c"protocol")?, "https:")? {
        c"https"
    } else {
        c"http"
    })?;
    let options = fields(
        p,
        &[
            ("method", text(p, "POST")?),
            (
                "headers",
                fields(
                    p,
                    &[
                        ("Content-Type", text(p, "application/json")?),
                        (
                            "Content-Length",
                            call(p.global()?.get(c"Buffer")?, c"byteLength", &[data])?,
                        ),
                    ],
                )?,
            ),
        ],
    )?;
    let req = call(
        transport,
        c"request",
        &[
            url,
            options,
            function(p, "", 1, 1, |p, a| {
                let h = p.get(c"webhookHealth")?;
                let status = a[0].get(c"statusCode")?;
                let ok = status.number()? >= 200. && status.number()? < 300.;
                h.set(c"lastSuccess", flag(p, ok)?)?;
                h.set(
                    c"lastError",
                    if ok {
                        text(p, "")?
                    } else {
                        cat(p, &[text(p, "HTTP ")?, status])?
                    },
                )?;
                call(a[0], c"resume", &[])?;
                undef(p)
            })?,
        ],
    )?;
    call(
        req,
        c"on",
        &[
            text(p, "error")?,
            function(p, "", 1, 1, |p, a| {
                p.get(c"webhookHealth")?
                    .set(c"lastSuccess", flag(p, false)?)?;
                p.get(c"webhookHealth")?
                    .set(c"lastError", a[0].get(c"message")?)?;
                call(
                    p.global()?.get(c"console")?,
                    c"error",
                    &[
                        text(p, "[multicc/push] Webhook send failed:")?,
                        a[0].get(c"message")?,
                    ],
                )?;
                undef(p)
            })?,
        ],
    )?;
    call(req, c"end", &[data])?;
    undef(p)
}

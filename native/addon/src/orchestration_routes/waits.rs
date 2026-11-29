use super::*;
pub(super) fn route<'a>(p: L<'a>, name: &str) -> Result<L<'a>> {
    let r = runtime(p)?;
    let req = p.get(c"req")?;
    let b = body(p)?;
    match name {
        "session-wait-post" => {
            let input = fields(
                p,
                &[
                    ("session", id(p)?),
                    ("mode", b.get(c"mode")?),
                    (
                        "cwd",
                        call(deps(p)?, c"cwdForSession", &[p.get(c"session")?])?,
                    ),
                ],
            )?;
            for k in [
                c"pollCmd",
                c"pollUrl",
                c"dedupeKey",
                c"untilContains",
                c"untilRegex",
                c"intervalSec",
                c"maxChecks",
                c"injectPrefix",
                c"timeoutSec",
            ] {
                let v = b.get(k)?;
                if k != c"dedupeKey" || !v.undefined()? {
                    input.set(k, v)?;
                }
            }
            let delay = coalesce(b.get(c"delaySec")?, b.get(c"delaySeconds")?)?;
            if !delay.nullish()? {
                input.set(c"delaySec", delay)?;
            }
            if !b.get(c"reason")?.nullish()? {
                input.set(c"reason", b.get(c"reason")?)?;
            }
            then(call(r, c"register", &[input])?, p, |p, a| {
                let reg = a[0];
                let token = reg.get(c"token")?;
                let url = if token.truthy()? {
                    text(
                        p,
                        &format!(
                            "{}://{}/api/wait/{}/resolve?token={}",
                            s(p.get(c"req")?.get(c"protocol")?)?,
                            s(header(p, "host")?)?,
                            s(reg.get(c"id")?)?,
                            s(token)?
                        ),
                    )?
                } else {
                    null(p)?
                };
                let out = fields(p, &[("ok", flag(p, true)?)])?;
                out.spread_from(reg)?;
                out.set(c"callbackUrl", url)?;
                out.set(c"status", or(reg.get(c"status")?, text(p, "pending")?)?)?;
                out.set(c"dueAt", or(reg.get(c"dueAt")?, null(p)?)?)?;
                respond(p, 200, out)
            })
        }
        "wait-resolve" => {
            let raw = req.get(c"body")?;
            let token = or(
                req.get(c"query")?.get(c"token")?,
                or(
                    req.get(c"headers")?.get(c"x-wait-token")?,
                    if raw.truthy()? {
                        raw.get(c"token")?
                    } else {
                        raw
                    },
                )?,
            )?;
            let data = if !raw.optional(c"data")?.undefined()? {
                raw.get(c"data")?
            } else if !raw.nullish()? && object(raw)? && !raw.is_array()? {
                let v = spread(raw)?;
                v.delete(c"token")?;
                v
            } else {
                coalesce(raw, text(p, "")?)?
            };
            then(
                call(r, c"resolveCallback", &[param(p, c"wid")?, token, data])?,
                p,
                |p, a| {
                    let v = spread(a[0])?;
                    let ok = v.get(c"ok")?.truthy()?;
                    let code = v.get(c"code")?;
                    let (status, msg) = match s(code)?.as_str() {
                        "invalid_token" => (403, text(p, "bad token")?),
                        "not_found" => (404, text(p, "wait not found")?),
                        "payload_conflict" => (
                            409,
                            text(p, "callback payload conflicts with resolved wait")?,
                        ),
                        _ => (400, code),
                    };
                    if !ok {
                        v.set(c"error", msg)?;
                    }
                    v.set(
                        c"duplicate",
                        flag(p, ok && v.get(c"idempotent")?.truthy()?)?,
                    )?;
                    v.set(
                        c"status",
                        or(
                            v.get(c"status")?,
                            if ok { text(p, "resolved")? } else { undef(p)? },
                        )?,
                    )?;
                    respond(p, if ok { 200 } else { status }, v)
                },
            )
        }
        "wait-cancel" => then(call(r, c"cancel", &[param(p, c"wid")?])?, p, |p, a| {
            let mut v = a[0];
            if !v.get(c"ok")?.truthy()? && v.get(c"code")?.is_string("not_found")? {
                let legacy = call(
                    deps(p)?.get(c"waitInjector")?,
                    c"cancel",
                    &[param(p, c"wid")?],
                )?;
                if legacy.get(c"ok")?.truthy()? {
                    v = copy(legacy, &[("status", text(p, "cancelled")?)])?;
                }
            }
            respond(p, result_status(v, "not_found")?, v)
        }),
        _ => {
            let id = if name == "v1-session-waits" {
                id(p)?
            } else {
                param(p, c"id")?
            };
            p.set(c"waitSession", id)?;
            then(call(r, c"listForSession", &[id])?, p, |p, a| {
                let d = deps(p)?;
                let legacy = call(
                    d.get(c"waitInjector")?,
                    c"listForSession",
                    &[p.get(c"waitSession")?],
                )?;
                let waits = list(a[0])?;
                legacy
                    .for_each(|row| push(waits, copy(row, &[("status", text(p, "pending")?)])?))?;
                if p.get(c"op")?.is_string("v1-session-waits")? {
                    let dtos = call(waits, c"map", &[d.get(c"toWaitDto")?])?;
                    let payload = fields(p, &[("waits", dtos), ("count", dtos.get(c"length")?)])?;
                    let ctx = call(d, c"requestContext", &[p.get(c"req")?, p.get(c"res")?])?;
                    return respond(p, 200, call(d, c"withApiMeta", &[payload, ctx])?);
                }
                p.set(c"waits", waits)?;
                then(call(runtime(p)?, c"stats", &[])?, p, |p, a| {
                    let legacy = call(deps(p)?.get(c"waitInjector")?, c"stats", &[])?;
                    let stats = merged(p, &[legacy, a[0]])?;
                    stats.set(
                        c"waits",
                        num(
                            p,
                            a[0].get(c"waits")?.number()? + legacy.get(c"waits")?.number()?,
                        )?,
                    )?;
                    stats.set(c"legacyWaits", legacy.get(c"waits")?)?;
                    respond(
                        p,
                        200,
                        fields(p, &[("waits", p.get(c"waits")?), ("stats", stats)])?,
                    )
                })
            })
        }
    }
}

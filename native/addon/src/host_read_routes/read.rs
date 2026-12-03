use super::*;

fn describe(v: L<'_>) -> Result<L<'_>> {
    let status = v.optional(c"status")?;
    let status = if integer(status)? && (400.0..600.0).contains(&status.number()?) {
        status
    } else {
        num(v, 500.)?
    };
    let code = v.optional(c"code")?;
    let message = v.optional(c"message")?;
    let safe = if v.optional(c"safe")?.truthy()? && message.kind()? == sys::ValueType::napi_string {
        message
    } else {
        null(v)?
    };
    let detail = if v.truthy()? {
        if message.truthy()? {
            message
        } else {
            string(v)?
        }
    } else {
        undef(v)?
    };
    fields(
        v,
        &[
            ("ok", flag(v, false)?),
            ("status", status),
            (
                "code",
                if code.kind()? == sys::ValueType::napi_string {
                    code
                } else {
                    null(v)?
                },
            ),
            ("safeMessage", safe),
            (
                "detail",
                or(detail, text(v, "host read operation failed")?)?,
            ),
        ],
    )
}
fn answer(v: L<'_>) -> Result<L<'_>> {
    fields(v, &[("ok", flag(v, true)?), ("payload", v)])
}
fn operation<'a>(s: L<'a>, body: L<'a>) -> Result<L<'a>> {
    if !object(body)? || body.nullish()? || body.is_array()? {
        return fields(s, &[("ok", flag(s, false)?)]);
    }
    let op = body.get(c"op")?;
    let deps = s.get(c"deps")?;
    let push_service = deps.get(c"push")?;
    let value = if op.is_string("vapid-key")? {
        let key = deps.get(c"vapidPublicKey")?;
        if key.undefined()? {
            call(deps, c"getVapidPublicKey", &[])?
        } else {
            key
        }
    } else if op.is_string("push-health")? {
        let endpoints = array(s)?;
        let health = array(s)?;
        let subs = push_service.get(c"subscriptions")?;
        subs.for_each(|entry| {
            let endpoint = entry.element(0)?;
            push(endpoints, endpoint)?;
            push(
                health,
                or(get(push_service.get(c"healthStats")?, endpoint)?, null(s)?)?,
            )
        })?;
        let cfg = push_service.get(c"cfg")?;
        let bark = if push_service.get(c"hasBarkDevices")?.truthy()? {
            call(push_service, c"hasBarkDevices", &[])?
        } else {
            flag(s, cfg.get(c"BARK_URL")?.truthy()?)?
        };
        fields(
            s,
            &[
                ("endpoints", endpoints),
                ("health", health),
                ("size", subs.get(c"size")?),
                ("globalStats", push_service.get(c"globalStats")?),
                ("barkConfigured", bark),
                ("barkHealth", push_service.get(c"barkHealth")?),
                (
                    "webhookConfigured",
                    flag(s, cfg.get(c"WEBHOOK_URL")?.truthy()?)?,
                ),
                ("webhookHealth", push_service.get(c"webhookHealth")?),
            ],
        )?
    } else if op.is_string("notify")? {
        let cfg = push_service.get(c"cfg")?;
        let url = cfg.get(c"BARK_URL")?;
        let has = if push_service.get(c"hasBarkDevices")?.truthy()? {
            call(push_service, c"hasBarkDevices", &[])?
        } else {
            flag(
                s,
                url.kind()? == sys::ValueType::napi_string && url.truthy()?,
            )?
        };
        let payload = fields(
            s,
            &[
                ("barkUrl", url),
                ("webhookUrl", cfg.get(c"WEBHOOK_URL")?),
                ("hasBark", has),
            ],
        )?;
        let devices = push_service.get(c"barkDevices")?;
        if devices.truthy()? {
            payload.set(c"barkDevices", call(devices, c"list", &[])?)?
        }
        payload
    } else if op.is_string("tunnel")? {
        call(deps.get(c"tunnel")?, c"getStatus", &[])?
    } else if op.is_string("access-token")? {
        fields(
            s,
            &[(
                "token",
                or(call(deps, c"getAccessToken", &[])?, text(s, "")?)?,
            )],
        )?
    } else {
        let pending = if op.is_string("power")? {
            let local = function(body, "isLocalRequest", 0, 0, |b, _| {
                flag(b, b.get(c"canEdit")?.is_true()?)
            })?;
            root(s)?
                .get(c"readPower")?
                .call_plain(&[copy(deps, &[("isLocalRequest", local)])?, obj(s)?])?
        } else if op.is_string("battery")? {
            s.get(c"readBattery")?.call_plain(&[])?
        } else {
            let key = if op.is_string("funnel")? {
                c"funnelStatus"
            } else if op.is_string("ipv6")? {
                c"ipv6Status"
            } else if op.is_string("sakurafrp")? {
                c"sakuraAccess"
            } else {
                return fields(s, &[("ok", flag(s, false)?)]);
            };
            call(deps.get(c"tunnel")?, key, &[])?
        };
        return then(pending, s, |_, a| answer(a[0]));
    };
    answer(value)
}
pub(super) fn create<'a>(p: L<'a>, deps: L<'a>) -> Result<L<'a>> {
    if !object(deps)? || deps.nullish()? {
        return Err(p.type_error("[host-read-host] dependencies are required"));
    }
    if deps.get(c"vapidPublicKey")?.undefined()? && !callable(deps.get(c"getVapidPublicKey")?)? {
        return Err(p.type_error("[host-read-host] dependency missing: getVapidPublicKey"));
    }
    if !callable(deps.get(c"getAccessToken")?)? {
        return Err(p.type_error("[host-read-host] dependency missing: getAccessToken"));
    }
    for key in [c"push", c"tunnel", c"macosPower"] {
        if !deps.get(key)?.truthy()? {
            return Err(p.type_error("[host-read-host] service dependencies are required"));
        }
    }
    let mut reader = deps.get(c"readBattery")?;
    if !callable(reader)? {
        reader = p.get(c"batteryReader")?.call_plain(&[])?;
    }
    let s = fields(p, &[("ports", p), ("deps", deps), ("readBattery", reader)])?;
    function(s, "handle", 1, 1, |s, a| {
        let work = async_result(s, || operation(s, a[0]))?;
        recover(work, s, |_, a| describe(a[0]))
    })
}

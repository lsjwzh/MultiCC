//! Internal notification port. Subscription writes roll back on persistence failure.
use super::util::*;
const PATH: &str = "/api/__host/push";
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    let out = defaulted_methods(p, &[("mountPushHostRoute", 1, 2, mount)])?;
    out.set(c"HOST_PATH", text(p, PATH)?)?;
    Ok(out)
}
fn class<'a>(p: L<'a>, group: &std::ffi::CStr, name: &std::ffi::CStr) -> Result<L<'a>> {
    root(p)?.get(c"eventPush")?.get(group)?.get(name)
}
fn mount<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    if !a[0].truthy()? || !callable(a[0].get(c"post")?)? {
        return Err(p.type_error("[push-host] Express-compatible app is required"));
    }
    let d = default_object(a[1])?;
    if !d.truthy()? || !object(d)? {
        return Err(p.type_error("[push-host] dependencies are required"));
    }
    let push = d.get(c"push")?;
    if !push.truthy()? || !object(push)? {
        return Err(p.type_error("[push-host] dependency missing: push"));
    }
    if !push.get(c"subscriptions")?.truthy()?
        || !callable(push.get(c"subscriptions")?.get(c"get")?)?
    {
        return Err(p.type_error("[push-host] dependency missing: push.subscriptions"));
    }
    if !push.get(c"cfg")?.truthy()? || !object(push.get(c"cfg")?)? {
        return Err(p.type_error("[push-host] dependency missing: push.cfg"));
    }
    for name in [
        "saveSubscriptions",
        "sendPushToAll",
        "sendBarkNotification",
        "sendWebhookNotification",
    ] {
        if !callable(push.get_key(text(p, name)?)?)? {
            return Err(p.type_error(&format!("[push-host] push service missing: {name}")));
        }
    }
    let business = or(d.get(c"businessPush")?, push.get(c"businessPush")?)?;
    if !business.truthy()? || !callable(business.get(c"notify")?)? {
        return Err(p.type_error("[push-host] dependency missing: businessPush"));
    }
    let p = fields(
        p,
        &[
            ("ports", root(p)?),
            ("push", push),
            ("business", business),
            (
                "isLocal",
                or(
                    d.get(c"isLocal")?,
                    root(p)?.get(c"locality")?.get(c"isLocalRequest")?,
                )?,
            ),
            (
                "logger",
                or(d.get(c"logger")?, p.global()?.get(c"console")?)?,
            ),
            (
                "now",
                or(d.get(c"now")?, p.global()?.get(c"Date")?.get(c"now")?)?,
            ),
            (
                "unknown",
                p.global()?
                    .get(c"Symbol")?
                    .call_plain(&[text(p, "unknown")?])?,
            ),
        ],
    )?;
    call(
        a[0],
        c"post",
        &[
            text(p, PATH)?,
            function(p, "", 2, 2, |p, a| {
                if !p.get(c"isLocal")?.call_plain(&[a[0]])?.truthy()? {
                    return error(a[1], 404, "not found", false);
                }
                let state = copy(
                    p,
                    &[("body", as_object(a[0].get(c"body")?)?), ("res", a[1])],
                )?;
                let promise = then(undef(p)?, state, |p, _| invoke(p, p.get(c"body")?))?;
                call(
                    promise,
                    c"then",
                    &[
                        function(state, "", 1, 1, |p, a| {
                            if a[0].equals(p.get(c"unknown")?)? {
                                return error(p.get(c"res")?, 400, "unknown host operation", false);
                            }
                            send(
                                p.get(c"res")?,
                                None,
                                fields(p, &[("ok", flag(p, true)?), ("value", a[0])])?,
                            )
                        })?,
                        function(state, "", 1, 1, |p, a| {
                            p.catch(|| {
                                let e = a[0];
                                let message = if e.truthy()? && e.get(c"message")?.truthy()? {
                                    e.get(c"message")?
                                } else {
                                    e
                                };
                                call(
                                    p.get(c"logger")?,
                                    c"error",
                                    &[cat(
                                        p,
                                        &[
                                            text(p, "[push-host] ")?,
                                            p.get(c"body")?.get(c"op")?,
                                            text(p, " failed: ")?,
                                            message,
                                        ],
                                    )?],
                                )
                            })?;
                            error(p.get(c"res")?, 500, "internal_error", false)
                        })?,
                    ],
                )
            })?,
        ],
    )?;
    undef(p)
}
fn ok(p: L<'_>) -> Result<L<'_>> {
    fields(p, &[("ok", flag(p, true)?)])
}
fn reply<'a>(p: L<'a>, code: L<'a>, body: L<'a>) -> Result<L<'a>> {
    fields(p, &[("status", code), ("body", body)])
}
fn clock_text<'a>(p: L<'a>, prefix: &str) -> Result<L<'a>> {
    cat(
        p,
        &[
            text(p, prefix)?,
            call(
                p.global()?.get(c"Date")?.construct(&[now(p)?])?,
                c"toLocaleTimeString",
                &[],
            )?,
        ],
    )
}
fn invoke<'a>(p: L<'a>, b: L<'a>) -> Result<L<'a>> {
    let push = p.get(c"push")?;
    let subs = push.get(c"subscriptions")?;
    match s(b.get(c"op")?)?.as_str() {
        "subscribe" | "unsubscribe" => subscription(p, b),
        "validate" => fields(p, &[("known", flag(p, has(subs, b.get(c"endpoint")?)?)?)]),
        "test" => {
            let payload = fields(
                p,
                &[
                    ("title", text(p, "MultiCC Test")?),
                    ("body", clock_text(p, "Push test at ")?),
                    ("type", text(p, "test")?),
                    ("tag", text(p, "multicc-test")?),
                    ("url", text(p, "/manage")?),
                ],
            )?;
            let state = copy(p, &[("payload", payload)])?;
            let promise = then(call(push, c"sendPushToAll", &[payload])?, state, |p, _| {
                let v = p.get(c"payload")?;
                call(
                    p.get(c"push")?,
                    c"sendBarkNotification",
                    &[v.get(c"title")?, v.get(c"body")?, v.get(c"url")?],
                )
            })?;
            let promise = then(promise, state, |p, _| {
                call(
                    p.get(c"push")?,
                    c"sendWebhookNotification",
                    &[p.get(c"payload")?],
                )
            })?;
            then(promise, state, |p, _| {
                fields(
                    p,
                    &[(
                        "subscribers",
                        p.get(c"push")?.get(c"subscriptions")?.get(c"size")?,
                    )],
                )
            })
        }
        "notify" => {
            let work = async_result(p, || {
                call(p.get(c"business")?, c"notify", &[b.get(c"body")?])
            })?;
            let work = then(work, p, |p, a| {
                reply(p, a[0].get(c"statusCode")?, a[0].get(c"body")?)
            })?;
            recover(work, p, |p, a| {
                let e = a[0];
                if !e.instance_of(class(p, c"business", c"BusinessPushRequestError")?)? {
                    return Err(e.throw_error());
                }
                let body = fields(
                    p,
                    &[
                        ("ok", flag(p, false)?),
                        ("delivered", flag(p, false)?),
                        ("deduped", flag(p, false)?),
                        ("error", e.get(c"code")?),
                    ],
                )?;
                if e.get(c"field")?.truthy()? {
                    body.set(c"field", e.get(c"field")?)?;
                }
                reply(p, e.get(c"statusCode")?, body)
            })
        }
        "test-bark" => {
            let configured = if push.get(c"hasBarkDevices")?.truthy()? {
                call(push, c"hasBarkDevices", &[])?
            } else {
                push.get(c"cfg")?.get(c"BARK_URL")?
            };
            if !configured.truthy()? {
                return fields(p, &[("configured", flag(p, false)?)]);
            }
            then(
                call(
                    push,
                    c"sendBarkNotification",
                    &[
                        text(p, "MultiCC Test")?,
                        clock_text(p, "Bark test at ")?,
                        text(p, "/manage")?,
                    ],
                )?,
                p,
                |p, a| {
                    fields(
                        p,
                        &[
                            ("configured", flag(p, true)?),
                            (
                                "ok",
                                flag(p, !(a[0].truthy()? && a[0].get(c"ok")?.is_false()?))?,
                            ),
                        ],
                    )
                },
            )
        }
        "test-webhook" => {
            if !push.get(c"cfg")?.get(c"WEBHOOK_URL")?.truthy()? {
                return fields(p, &[("configured", flag(p, false)?)]);
            }
            then(
                call(
                    push,
                    c"sendWebhookNotification",
                    &[fields(
                        p,
                        &[
                            ("title", text(p, "MultiCC Test")?),
                            ("body", clock_text(p, "Webhook test at ")?),
                            ("type", text(p, "test")?),
                        ],
                    )?],
                )?,
                p,
                |p, _| fields(p, &[("configured", flag(p, true)?)]),
            )
        }
        "channel-get" | "channel-replace" | "channel-upsert" | "channel-remove"
        | "test-channel" => channel(p, b),
        "fcm-status" => call(push.get(c"fcmDevices")?, c"status", &[]),
        "fcm-register" => call(push.get(c"fcmDevices")?, c"register", &[b.get(c"body")?]),
        "fcm-remove" => call(push.get(c"fcmDevices")?, c"remove", &[b.get(c"body")?]),
        "fcm-test" => call(
            push.get(c"fcmDevices")?,
            c"send",
            &[
                fields(
                    p,
                    &[
                        ("title", text(p, "MultiCC")?),
                        ("body", text(p, "FCM test")?),
                    ],
                )?,
                b.get(c"id")?,
            ],
        ),
        "bark-list" => {
            let result = (|| {
                fields(
                    p,
                    &[("devices", call(push.get(c"barkDevices")?, c"list", &[])?)],
                )
            })();
            match result {
                Ok(v) => Ok(v),
                Err(e) => bark_error(p, &mut [caught_value(p, e)?]),
            }
        }
        "bark-action" => recover(
            async_result(p, || bark_action(p, or(b.get(c"body")?, obj(p)?)?))?,
            p,
            bark_error,
        ),
        _ => p.get(c"unknown"),
    }
}
fn subscription<'a>(p: L<'a>, b: L<'a>) -> Result<L<'a>> {
    let subscribe = eq(b.get(c"op")?, "subscribe")?;
    let subs = p.get(c"push")?.get(c"subscriptions")?;
    let body = if subscribe {
        b.get(c"body")?
    } else {
        or(b.get(c"body")?, obj(p)?)?
    };
    if subscribe && (!body.truthy()? || !body.get(c"endpoint")?.truthy()?) {
        return reply(
            p,
            num(p, 400.)?,
            fields(p, &[("error", text(p, "Invalid subscription")?)])?,
        );
    }
    let endpoint = body.get(c"endpoint")?;
    if !subscribe && (!endpoint.truthy()? || !has(subs, endpoint)?) {
        return ok(p);
    }
    let previous = get(subs, endpoint)?;
    let existed = has(subs, endpoint)?;
    if subscribe {
        put(subs, endpoint, body)?;
    } else {
        delete(subs, endpoint)?;
    }
    let state = copy(
        p,
        &[
            ("subs", subs),
            ("endpoint", endpoint),
            ("previous", previous),
            ("existed", flag(p, existed)?),
            ("subscribe", flag(p, subscribe)?),
        ],
    )?;
    let saved = async_result(p, || call(p.get(c"push")?, c"saveSubscriptions", &[]))?;
    let saved = recover(saved, state, |p, a| {
        if p.get(c"existed")?.truthy()? {
            put(p.get(c"subs")?, p.get(c"endpoint")?, p.get(c"previous")?)?;
        } else {
            delete(p.get(c"subs")?, p.get(c"endpoint")?)?;
        }
        Err(a[0].throw_error())
    })?;
    then(saved, state, |p, _| {
        if p.get(c"subscribe")?.truthy()? {
            p.catch(|| {
                call(
                    p.get(c"logger")?,
                    c"log",
                    &[cat(
                        p,
                        &[
                            text(p, "[multicc/push] New subscription (")?,
                            p.get(c"subs")?.get(c"size")?,
                            text(p, " total)")?,
                        ],
                    )?],
                )
            })?;
        }
        ok(p)
    })
}
fn other_channels(push: L<'_>) -> Result<L<'_>> {
    let devices = push.get(c"fcmDevices")?;
    let mut fcm = 0.;
    if devices.truthy()? && callable(devices.get(c"list")?)? {
        let list = call(devices, c"list", &[])?;
        for i in 0..length(list)? {
            if !list.element(i)?.get(c"enabled")?.is_false()? {
                fcm += 1.;
            }
        }
    } else if devices.truthy()?
        && devices.get(c"hasEnabled")?.truthy()?
        && call(devices, c"hasEnabled", &[])?.truthy()?
    {
        fcm = 1.;
    }
    let bark = if push.get(c"hasBarkDevices")?.truthy()? {
        call(push, c"hasBarkDevices", &[])?.truthy()?
    } else {
        push.get(c"cfg")?.get(c"BARK_URL")?.truthy()?
    };
    let webhook = push.get(c"cfg")?.get(c"WEBHOOK_URL")?.truthy()?;
    fields(
        push,
        &[
            ("webPush", push.get(c"subscriptions")?.get(c"size")?),
            ("fcm", num(push, fcm)?),
            ("bark", flag(push, bark)?),
            ("webhook", flag(push, webhook)?),
            (
                "any",
                flag(
                    push,
                    size(push.get(c"subscriptions")?)? > 0. || fcm > 0. || bark || webhook,
                )?,
            ),
        ],
    )
}
fn channel<'a>(p: L<'a>, b: L<'a>) -> Result<L<'a>> {
    let op = s(b.get(c"op")?)?;
    let work = async_result(p, || {
        let channels = p.get(c"push")?.get(c"channelSubscriptions")?;
        match op.as_str() {
            "channel-get" => call(channels, c"list", &[]),
            "channel-replace" => call(channels, c"replace", &[b.get(c"subscriptions")?]),
            "channel-upsert" => call(channels, c"upsert", &[or(b.get(c"body")?, obj(p)?)?]),
            "channel-remove" => call(channels, c"remove", &[string(b.get(c"id")?)?]),
            _ => call(channels, c"test", &[or(b.get(c"body")?, obj(p)?)?]),
        }
    })?;
    let work = if op == "test-channel" {
        work
    } else {
        then(work, p, |p, a| {
            fields(
                p,
                &[
                    ("subscriptions", a[0]),
                    ("otherChannels", other_channels(p.get(c"push")?)?),
                ],
            )
        })?
    };
    recover(work, p, |p, a| {
        let e = a[0];
        if !e.instance_of(class(p, c"channels", c"ChannelSubscriptionError")?)? {
            return Err(e.throw_error());
        }
        fields(
            p,
            &[("channelError", pick(e, &[c"status", c"message", c"code"])?)],
        )
    })
}
fn bark_error<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let e = a[0];
    if !e.instance_of(class(p, c"bark", c"BarkDeviceError")?)? {
        return Err(e.throw_error());
    }
    reply(
        p,
        e.get(c"status")?,
        fields(p, &[("error", e.get(c"code")?)])?,
    )
}
fn bark_action<'a>(p: L<'a>, input: L<'a>) -> Result<L<'a>> {
    let devices = p.get(c"push")?.get(c"barkDevices")?;
    match s(input.get(c"action")?)?.as_str() {
        "add" => {
            let id = call(devices, c"add", &[input])?;
            return reply(
                p,
                num(p, 200.)?,
                fields(
                    p,
                    &[
                        ("ok", flag(p, true)?),
                        ("id", id),
                        ("devices", call(devices, c"list", &[])?),
                    ],
                )?,
            );
        }
        "update" => {
            call(devices, c"update", &[input.get(c"id")?, input])?;
        }
        "remove" => {
            call(devices, c"remove", &[input.get(c"id")?])?;
        }
        "test" => {
            let id = input.get(c"id")?;
            if id.kind()? != sys::ValueType::napi_string || !id.truthy()? {
                return Err(class(p, c"bark", c"BarkDeviceError")?
                    .construct(&[text(p, "device_not_found")?, num(p, 404.)?])?
                    .throw_error());
            }
            return then(
                call(
                    devices,
                    c"send",
                    &[
                        text(p, "MultiCC 测试提醒")?,
                        text(p, "收到这条通知，说明这台手机可以接收 MultiCC 提醒。")?,
                        text(p, "")?,
                        id,
                    ],
                )?,
                p,
                |p, a| {
                    let success = a[0].get(c"ok")?.truthy()?;
                    let body = spread(a[0])?;
                    if !success {
                        body.set(c"error", text(p, "bark_test_failed")?)?;
                    }
                    reply(p, num(p, if success { 200. } else { 502. })?, body)
                },
            );
        }
        _ => {
            return Err(class(p, c"bark", c"BarkDeviceError")?
                .construct(&[text(p, "invalid_action")?])?
                .throw_error())
        }
    }
    reply(
        p,
        num(p, 200.)?,
        fields(
            p,
            &[
                ("ok", flag(p, true)?),
                ("devices", call(devices, c"list", &[])?),
            ],
        )?,
    )
}

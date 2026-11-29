//! Lazy service composition. Its exported Maps and configuration retain identity.
use super::{bark, business, channels, fcm, service_send, util::*};
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    defaulted_methods(
        p,
        &[("createPushService", 0, 1, |p, a| {
            create(p, default_object(a[0])?)
        })],
    )
}
pub(super) fn create<'a>(p: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let env = root(p)?.get(c"process")?.get(c"env")?;
    let paths = if options.get(c"paths")?.undefined()? {
        call(
            root(p)?.get(c"appPaths")?,
            c"createPaths",
            &[fields(p, &[("dataDir", env.get(c"MULTICC_DATA_DIR")?)])?],
        )?
    } else {
        options.get(c"paths")?
    };
    let webpush = if options.get(c"webpush")?.undefined()? {
        root(p)?.get(c"loadWebPush")?.call_plain(&[])?
    } else {
        options.get(c"webpush")?
    };
    let state = fields(
        p,
        &[
            ("ports", root(p)?),
            ("paths", paths),
            ("webpush", webpush),
            (
                "cfg",
                fields(
                    p,
                    &[
                        ("BARK_URL", or(env.get(c"BARK_URL")?, text(p, "")?)?),
                        ("WEBHOOK_URL", or(env.get(c"WEBHOOK_URL")?, text(p, "")?)?),
                    ],
                )?,
            ),
            ("subscriptions", map(p)?),
            ("healthStats", map(p)?),
            (
                "globalStats",
                fields(
                    p,
                    &[
                        ("totalSent", num(p, 0.)?),
                        ("totalSuccess", num(p, 0.)?),
                        ("totalFail", num(p, 0.)?),
                        ("lastPushTime", num(p, 0.)?),
                        ("lastPushType", text(p, "")?),
                        ("lastPushSessionId", text(p, "")?),
                    ],
                )?,
            ),
            ("barkHealth", health(p)?),
            ("webhookHealth", health(p)?),
        ],
    )?;
    let device = if options.get(c"fcmDevices")?.undefined()? {
        fcm::create(
            p,
            &mut [fields(p, &[("file", paths.get(c"fcmDevicesFile")?)])?],
        )?
    } else {
        options.get(c"fcmDevices")?
    };
    state.set(c"fcmDevices", device)?;
    let device = if options.get(c"barkDevices")?.undefined()? {
        bark::create(
            p,
            &mut [fields(
                p,
                &[
                    ("file", paths.get(c"barkDevicesFile")?),
                    (
                        "getLegacyUrl",
                        function(state, "", 0, 0, |p, _| p.get(c"cfg")?.get(c"BARK_URL"))?,
                    ),
                ],
            )?],
        )?
    } else {
        options.get(c"barkDevices")?
    };
    state.set(c"barkDevices", device)?;
    let subscriptions = if options.get(c"channelSubscriptions")?.undefined()? {
        channels::create(
            p,
            &mut [fields(
                p,
                &[
                    ("file", paths.get(c"channelSubscriptionsFile")?),
                    ("logger", p.global()?.get(c"console")?),
                ],
            )?],
        )?
    } else {
        options.get(c"channelSubscriptions")?
    };
    state.set(c"channelSubscriptions", subscriptions)?;
    let out = methods(
        state,
        &[
            ("applyEnvUpdates", 1, |p, a| {
                for key in [c"BARK_URL", c"WEBHOOK_URL"] {
                    if !a[0].get(key)?.undefined()? {
                        p.get(c"cfg")?.set(key, a[0].get(key)?)?;
                    }
                }
                undef(p)
            }),
            ("getHealthEntry", 1, |p, a| entry(p, a[0])),
            ("loadSubscriptions", 0, |p, _| {
                load(p)?;
                undef(p)
            }),
            ("saveSubscriptions", 0, |p, _| {
                save(p)?;
                undef(p)
            }),
            ("resolvePushPayload", 2, |_, a| resolve(a[0], a[1])),
            ("sendPushToAll", 1, |p, a| {
                async_result(p, || service_send::send(p, a[0]))
            }),
            ("hasBarkDevices", 0, |p, _| {
                Ok(
                    p.catch(|| call(p.get(c"barkDevices")?, c"hasEnabled", &[]))?
                        .unwrap_or(flag(p, false)?),
                )
            }),
            ("sendBarkNotification", 3, |p, a| {
                async_result(p, || service_send::bark(p, a))
            }),
            ("sendWebhookNotification", 1, service_send::webhook),
        ],
    )?;
    load(state)?;
    let business = business::create(
        p,
        fields(
            p,
            &[
                ("sendPushToAll", out.get(c"sendPushToAll")?),
                ("receiptsFile", paths.get(c"pushNotificationReceiptsFile")?),
                ("logger", p.global()?.get(c"console")?),
            ],
        )?,
    )?;
    for key in [
        c"cfg",
        c"subscriptions",
        c"healthStats",
        c"globalStats",
        c"barkHealth",
        c"barkDevices",
        c"fcmDevices",
        c"channelSubscriptions",
        c"webhookHealth",
    ] {
        out.set(key, state.get(key)?)?;
    }
    out.set(c"businessPush", business)?;
    Ok(out)
}
fn health(p: L<'_>) -> Result<L<'_>> {
    fields(
        p,
        &[
            ("lastSendTime", num(p, 0.)?),
            ("lastSuccess", flag(p, true)?),
            ("lastError", text(p, "")?),
        ],
    )
}
pub(super) fn resolve<'a>(payload: L<'a>, subscription: L<'a>) -> Result<L<'a>> {
    if callable(payload)? {
        payload.call_plain(&[subscription])
    } else {
        Ok(payload)
    }
}
pub(super) fn entry<'a>(p: L<'a>, endpoint: L<'a>) -> Result<L<'a>> {
    let health = p.get(c"healthStats")?;
    if !has(health, endpoint)? {
        put(
            health,
            endpoint,
            fields(
                p,
                &[
                    ("successCount", num(p, 0.)?),
                    ("failCount", num(p, 0.)?),
                    ("lastSuccessTime", num(p, 0.)?),
                    ("lastFailTime", num(p, 0.)?),
                    ("lastFailReason", text(p, "")?),
                    ("consecutiveFails", num(p, 0.)?),
                ],
            )?,
        )?;
    }
    get(health, endpoint)
}
fn load(p: L<'_>) -> Result<()> {
    p.catch(|| {
        let file = p.get(c"paths")?.get(c"pushSubscriptionsFile")?;
        if call(root(p)?.get(c"fs")?, c"existsSync", &[file])?.truthy()? {
            let data = read_json(p, file)?;
            clear(p.get(c"subscriptions")?)?;
            data.for_each(|s| put(p.get(c"subscriptions")?, s.get(c"endpoint")?, s))?;
            call(
                p.global()?.get(c"console")?,
                c"log",
                &[cat(
                    p,
                    &[
                        text(p, "[multicc/push] Loaded ")?,
                        num(p, size(p.get(c"subscriptions")?)?)?,
                        text(p, " push subscription(s)")?,
                    ],
                )?],
            )?;
        }
        undef(p)
    })?;
    Ok(())
}
pub(super) fn save(p: L<'_>) -> Result<()> {
    let saved = (|| {
        root(p)?.get(c"writeJson")?.call_plain(&[
            p.get(c"paths")?.get(c"pushSubscriptionsFile")?,
            list(call(p.get(c"subscriptions")?, c"values", &[])?)?,
        ])
    })();
    if let Err(e) = saved {
        let e = caught_value(p, e)?;
        call(
            p.global()?.get(c"console")?,
            c"error",
            &[
                text(p, "[multicc/push] Failed to save subscriptions:")?,
                e.get(c"message")?,
            ],
        )?;
        return Err(e.throw_error());
    }
    Ok(())
}

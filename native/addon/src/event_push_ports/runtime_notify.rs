//! Localized notification fanout and host alerts, with isolated delivery failures.
use super::{runtime, util::*};
fn fire<'a>(p: L<'a>, label: &str, callback: impl FnOnce() -> Result<L<'a>>) -> Result<()> {
    let sent = (|| {
        let value = callback()?;
        if value.truthy()? && callable(value.get(c"then")?)? {
            let frame = fields(p, &[("state", p), ("label", text(p, label)?)])?;
            call(
                value,
                c"catch",
                &[function(frame, "", 1, 1, |f, a| {
                    runtime::warn(f.get(c"state")?, &s(f.get(c"label")?)?, a[0])?;
                    undef(f)
                })?],
            )?;
        }
        Ok(())
    })();
    if let Err(e) = sent {
        runtime::warn(p, label, caught_value(p, e)?)?;
    }
    Ok(())
}
fn payload<'a>(f: L<'a>, locale: L<'a>) -> Result<L<'a>> {
    let p = f.get(c"state")?;
    let sid = f.get(c"sid")?;
    let options = f.get(c"options")?;
    let copy = call(
        root(p)?.get(c"notificationCopy")?,
        c"notificationCopy",
        &[f.get(c"spec")?, locale, f.get(c"goalState")?],
    )?;
    let out = fields(
        p,
        &[
            (
                "title",
                cat(
                    p,
                    &[
                        text(p, "MultiCC #")?,
                        sid,
                        text(p, ": ")?,
                        copy.get(c"title")?,
                    ],
                )?,
            ),
            (
                "body",
                cat(
                    p,
                    &[f.get(c"message")?, text(p, "\n")?, f.get(c"shortCwd")?],
                )?,
            ),
            ("sessionId", sid),
            ("type", f.get(c"type")?),
            ("locale", copy.get(c"locale")?),
            ("tag", cat(p, &[text(p, "multicc-")?, sid])?),
            ("url", text(p, "/manage")?),
        ],
    )?;
    if options.truthy()? && options.get(c"classifyState")?.truthy()? {
        out.set(c"classifyState", options.get(c"classifyState")?)?;
    }
    if f.get(c"goalState")?.truthy()? {
        out.set(c"goalState", f.get(c"goalState")?)?;
    }
    Ok(out)
}
pub(super) fn notify<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    if p.get(c"stopped")?.truthy()? {
        return flag(p, false);
    }
    let sid = a[0];
    let kind = a[1];
    let message = a[2];
    let options = a[3];
    let m = runtime::init(p, sid)?;
    let timestamp = now(p)?;
    if timestamp.number()? - m.get(c"lastPushTime")?.number()? < p.get(c"cooldownMs")?.number()? {
        return flag(p, false);
    }
    m.set(c"lastPushTime", timestamp)?;
    let session = get(p.get(c"sessions")?, sid)?;
    let cwd = if session.truthy()? {
        string(or(session.get(c"cwd")?, text(p, "")?)?)?
    } else {
        text(p, "")?
    };
    let short = if length(cwd)? > 30 {
        cat(p, &[text(p, "...")?, slice(cwd, -27., None)?])?
    } else {
        cwd
    };
    let spec = or(
        if options.truthy()? {
            options.get(c"classifyState")?
        } else {
            options
        },
        kind,
    )?;
    let goal = if options.truthy()? && options.get(c"goalState")?.truthy()? {
        string(options.get(c"goalState")?)?
    } else {
        null(p)?
    };
    let frame = fields(
        p,
        &[
            ("state", p),
            ("sid", sid),
            ("type", kind),
            ("message", message),
            ("options", options),
            ("spec", spec),
            ("goalState", goal),
            ("shortCwd", short),
        ],
    )?;
    let payload = payload(frame, text(p, "zh")?)?;
    let push = p.get(c"push")?;
    let stats = push.get(c"globalStats")?;
    stats.set(c"lastPushTime", timestamp)?;
    stats.set(c"lastPushType", kind)?;
    stats.set(c"lastPushSessionId", sid)?;
    fire(p, "web push failed", || {
        call(
            push,
            c"sendPushToAll",
            &[function(frame, "", 1, 1, |f, a| {
                self::payload(f, a[0].get(c"locale")?)
            })?],
        )
    })?;
    if push.get(c"fcmDevices")?.truthy()? {
        fire(p, "FCM notification failed", || {
            call(
                push.get(c"fcmDevices")?,
                c"send",
                &[function(frame, "", 1, 1, |f, a| {
                    self::payload(f, a[0].get(c"locale")?)
                })?],
            )
        })?;
    }
    fire(p, "Bark notification failed", || {
        call(
            push,
            c"sendBarkNotification",
            &[
                payload.get(c"title")?,
                cat(p, &[message, text(p, " ")?, short])?,
                payload.get(c"url")?,
            ],
        )
    })?;
    fire(p, "webhook notification failed", || {
        call(push, c"sendWebhookNotification", &[payload])
    })?;
    route(p, sid, kind, message, options, timestamp)?;
    p.catch(|| {
        call(
            p.get(c"logger")?,
            c"log",
            &[cat(
                p,
                &[
                    text(p, "[multicc/push] Sent ")?,
                    kind,
                    text(p, " notification for session ")?,
                    sid,
                ],
            )?],
        )
    })?;
    Ok(payload)
}
fn route<'a>(
    p: L<'a>,
    sid: L<'a>,
    kind: L<'a>,
    message: L<'a>,
    options: L<'a>,
    timestamp: L<'a>,
) -> Result<()> {
    let subscriptions = p.get(c"push")?.get(c"channelSubscriptions")?;
    if !subscriptions.truthy()? || !call(subscriptions, c"hasEnabled", &[])?.truthy()? {
        return Ok(());
    }
    let category = call(
        registry(p)?,
        c"categoryOfPush",
        &[
            kind,
            if options.truthy()? {
                options.get(c"classifyState")?
            } else {
                options
            },
        ],
    )?;
    if !category.truthy()? {
        return Ok(());
    }
    if eq(category, "error")?
        && options.truthy()?
        && eq(options.get(c"errorCategory")?, "cancel_shutdown")?
    {
        return Ok(());
    }
    fire(p, "plugin channel delivery failed", || {
        call(
            subscriptions,
            c"dispatch",
            &[fields(
                p,
                &[
                    ("sessionId", sid),
                    ("category", category),
                    ("summary", string(or(message, text(p, "")?)?)?),
                    ("occurredAt", timestamp),
                ],
            )?],
        )
    })
}
pub(super) fn host<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let alert = a[0];
    if p.get(c"stopped")?.truthy()? || !alert.truthy()? || !object(alert)? {
        return flag(p, false);
    }
    let title = slice(
        string(or(
            alert.get(c"title")?,
            or(alert.get(c"key")?, text(p, "")?)?,
        )?)?,
        0.,
        Some(120.),
    )?;
    let body = slice(
        string(or(alert.get(c"body")?, text(p, "")?)?)?,
        0.,
        Some(500.),
    )?;
    let source = slice(
        string(or(alert.get(c"source")?, text(p, "host")?)?)?,
        0.,
        Some(64.),
    )?;
    let key = slice(
        string(or(alert.get(c"key")?, text(p, "")?)?)?,
        0.,
        Some(64.),
    )?;
    let payload = fields(
        p,
        &[
            ("title", cat(p, &[text(p, "MultiCC: ")?, title])?),
            ("body", body),
            ("type", text(p, "alert")?),
            (
                "level",
                text(
                    p,
                    if eq(alert.get(c"level")?, "critical")? {
                        "critical"
                    } else {
                        "warn"
                    },
                )?,
            ),
            ("source", source),
            ("key", key),
            (
                "tag",
                cat(
                    p,
                    &[
                        text(p, "multicc-alert-")?,
                        source,
                        text(p, "-")?,
                        slice(
                            string(or(alert.get(c"key")?, text(p, "")?)?)?,
                            0.,
                            Some(64.),
                        )?,
                    ],
                )?,
            ),
            ("url", text(p, "/air")?),
        ],
    )?;
    let push = p.get(c"push")?;
    fire(p, "web push failed", || {
        call(
            push,
            c"sendPushToAll",
            &[function(payload, "", 0, 0, constant)?],
        )
    })?;
    if push.get(c"fcmDevices")?.truthy()? {
        fire(p, "FCM notification failed", || {
            call(
                push.get(c"fcmDevices")?,
                c"send",
                &[function(payload, "", 0, 0, constant)?],
            )
        })?;
    }
    fire(p, "Bark notification failed", || {
        call(
            push,
            c"sendBarkNotification",
            &[payload.get(c"title")?, body, payload.get(c"url")?],
        )
    })?;
    fire(p, "webhook notification failed", || {
        call(push, c"sendWebhookNotification", &[payload])
    })?;
    p.catch(|| {
        call(
            p.get(c"logger")?,
            c"log",
            &[cat(
                p,
                &[
                    text(p, "[multicc/push] Sent ")?,
                    payload.get(c"level")?,
                    text(p, " alert ")?,
                    payload.get(c"key")?,
                    text(p, " from ")?,
                    source,
                ],
            )?],
        )
    })?;
    Ok(payload)
}

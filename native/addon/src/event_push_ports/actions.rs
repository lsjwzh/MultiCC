//! Event action dispatch; policy and sequencing live here, effects are injected ports.
use super::{actions_webhook, util::*};
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    let types = fields(
        p,
        &[
            ("task.failed", text(p, "error")?),
            ("task.achieved", text(p, "succeeded")?),
            ("task.finished", text(p, "succeeded")?),
            ("task.needs_interaction", text(p, "waiting")?),
            ("task.waiting_user", text(p, "waiting")?),
            ("task.waiting_background", text(p, "waiting")?),
        ],
    )?
    .freeze()?;
    let owner = fields(p, &[("ports", root(p)?), ("types", types)])?;
    let actions = methods(
        owner,
        &[
            ("inject-prompt", 3, |p, a| {
                async_result(p, || inject(p, a[0], a[1], a[2]))
            }),
            ("webhook", 3, |p, a| {
                async_result(p, || actions_webhook::run(p, a[0], a[1], a[2]))
            }),
            ("notify", 3, |p, a| {
                async_result(p, || notify(p, a[0], a[1], a[2]))
            }),
            ("channel", 3, |p, a| {
                async_result(p, || channel(p, a[0], a[1], a[2]))
            }),
        ],
    )?
    .freeze()?;
    let out = defaulted_methods(
        p,
        &[
            ("isPrivateAddress", 1, 1, |p, a| {
                flag(p, actions_webhook::private(p, a[0])?)
            }),
            ("webhookBody", 1, 2, |_, a| {
                actions_webhook::body(a[0], with_default(a[1], flag(a[0], false)?)?)
            }),
            ("sign", 3, 3, |p, a| {
                actions_webhook::sign(p, a[0], a[1], a[2])
            }),
        ],
    )?;
    out.set(c"ACTIONS", actions)?;
    out.set(c"NOTIFY_TYPE", types)?;
    Ok(out)
}
pub(super) fn result<'a>(p: L<'a>, ok: bool, error: Option<&str>) -> Result<L<'a>> {
    let out = fields(p, &[("ok", flag(p, ok)?)])?;
    if let Some(error) = error {
        out.set(c"error", text(p, error)?)?;
    }
    Ok(out)
}
fn notify<'a>(p: L<'a>, event: L<'a>, rule: L<'a>, ctx: L<'a>) -> Result<L<'a>> {
    let kind = or(
        p.get(c"types")?.get_key(event.get(c"type")?)?,
        text(p, "waiting")?,
    )?;
    let data = event.get(c"data")?;
    let goal = slice(
        string(or(data.get(c"goal")?, text(p, "")?)?)?,
        0.,
        Some(80.),
    )?;
    let message = if rule.get(c"action")?.get(c"message")?.truthy()? {
        rule.get(c"action")?.get(c"message")?
    } else {
        cat(
            p,
            &[
                event.get(c"type")?,
                if goal.truthy()? {
                    cat(p, &[text(p, " · ")?, goal])?
                } else {
                    text(p, "")?
                },
            ],
        )?
    };
    let options = obj(p)?;
    for key in [c"classifyState", c"goalState"] {
        let v = data.get(key)?;
        if v.truthy()? {
            options.set(key, v)?;
        }
    }
    let outcome = call(
        ctx,
        c"notify",
        &[
            or(event.get(c"sessionId")?, text(p, "events")?)?,
            kind,
            message,
            options,
        ],
    )?;
    result(p, !outcome.equals(flag(p, false)?)?, None)
}
fn channel<'a>(p: L<'a>, event: L<'a>, rule: L<'a>, ctx: L<'a>) -> Result<L<'a>> {
    let action = rule.get(c"action")?;
    let ts = event.get(c"ts")?;
    let at = if ts.kind()? == sys::ValueType::napi_number {
        ts
    } else {
        let parsed = call(p.global()?.get(c"Date")?, c"parse", &[ts])?;
        if parsed.truthy()? {
            parsed
        } else {
            call(ctx, c"now", &[])?
        }
    };
    let payload = call(
        registry(p)?,
        c"delivery",
        &[fields(
            p,
            &[
                ("target", action.get(c"target")?),
                ("source", cat(p, &[text(p, "hook:")?, rule.get(c"id")?])?),
                ("sessionId", event.get(c"sessionId")?),
                (
                    "category",
                    call(registry(p)?, c"categoryOfEvent", &[event.get(c"type")?])?,
                ),
                (
                    "summary",
                    or(
                        action.get(c"message")?,
                        string(or(event.get(c"data")?.get(c"goal")?, text(p, "")?)?)?,
                    )?,
                ),
                ("occurredAt", at),
            ],
        )?],
    )?;
    then(
        call(ctx, c"deliverChannel", &[action.get(c"plugin")?, payload])?,
        p,
        |p, a| {
            let value = a[0];
            if value.truthy()? && value.get(c"ok")?.truthy()? {
                return fields(
                    p,
                    &[
                        ("ok", flag(p, true)?),
                        ("deliveryId", coalesce(value.get(c"deliveryId")?, null(p)?)?),
                    ],
                );
            }
            fields(
                p,
                &[
                    ("ok", flag(p, false)?),
                    (
                        "error",
                        slice(
                            string(or(
                                if value.truthy()? {
                                    value.get(c"error")?
                                } else {
                                    value
                                },
                                text(p, "channel delivery failed")?,
                            )?)?,
                            0.,
                            Some(200.),
                        )?,
                    ),
                ],
            )
        },
    )
}
fn inject<'a>(p: L<'a>, event: L<'a>, rule: L<'a>, ctx: L<'a>) -> Result<L<'a>> {
    let state = fields(
        p,
        &[
            ("ports", root(p)?),
            ("event", event),
            ("rule", rule),
            ("ctx", ctx),
        ],
    )?;
    let action = rule.get(c"action")?;
    if action.get(c"newSession")?.truthy()? {
        return then(async_result(p, || create_target(state))?, state, |p, a| {
            if a[0].get(c"error")?.truthy()? {
                return fields(
                    p,
                    &[("ok", flag(p, false)?), ("error", a[0].get(c"error")?)],
                );
            }
            inject_target(p, a[0].get(c"sessionId")?)
        });
    }
    inject_target(
        state,
        or(action.get(c"targetSessionId")?, event.get(c"sessionId")?)?,
    )
}
fn create_target(p: L<'_>) -> Result<L<'_>> {
    let event = p.get(c"event")?;
    let rule = p.get(c"rule")?;
    let ctx = p.get(c"ctx")?;
    let spec = rule.get(c"action")?.get(c"newSession")?;
    let source = if event.get(c"sessionId")?.truthy()? {
        call(ctx, c"sessionInfo", &[event.get(c"sessionId")?])?
    } else {
        null(p)?
    };
    let source_dir = if source.truthy()? {
        source.get(c"dirId")?
    } else {
        source
    };
    let dir = or(
        spec.get(c"dirId")?,
        or(source_dir, or(event.get(c"dirId")?, text(p, "")?)?)?,
    )?;
    if !dir.truthy()? {
        return fields(
            p,
            &[("error", text(p, "no workspace for the new session")?)],
        );
    }
    let title = or(
        spec.get(c"title")?,
        or(
            rule.get(c"name")?,
            or(
                slice(
                    string(or(event.get(c"data")?.get(c"goal")?, text(p, "")?)?)?,
                    0.,
                    Some(60.),
                )?,
                text(p, "Hook")?,
            )?,
        )?,
    )?;
    let cli = or(
        spec.get(c"cli")?,
        or(
            if source.truthy()? {
                source.get(c"cli")?
            } else {
                source
            },
            text(p, "claude")?,
        )?,
    )?;
    let key = slice(
        replace(
            cat(
                p,
                &[
                    text(p, "hook:")?,
                    event.get(c"eventId")?,
                    text(p, ":")?,
                    rule.get(c"id")?,
                ],
            )?,
            r"[^\w.:-]",
            "g",
            "_",
        )?,
        0.,
        Some(160.),
    )?;
    then(
        call(
            ctx,
            c"createSession",
            &[fields(
                p,
                &[
                    ("dirId", dir),
                    ("title", slice(title, 0., Some(120.))?),
                    ("cli", cli),
                    ("clientMsgId", key),
                ],
            )?],
        )?,
        p,
        |p, a| {
            if a[0].truthy()? && a[0].get(c"sessionId")?.truthy()? {
                fields(p, &[("sessionId", a[0].get(c"sessionId")?)])
            } else {
                fields(p, &[("error", text(p, "session create failed")?)])
            }
        },
    )
}
fn inject_target<'a>(p: L<'a>, target: L<'a>) -> Result<L<'a>> {
    if !target.truthy()? {
        return result(p, false, Some("no target session"));
    }
    p.set(c"target", target)?;
    let rule = p.get(c"rule")?;
    let prompt = call(
        root(p)?.get(c"eventPolicy")?.get(c"envelope")?,
        c"renderInjection",
        &[p.get(c"event")?, rule.get(c"action")?.get(c"prompt")?],
    )?;
    then(
        call(p.get(c"ctx")?, c"injectPrompt", &[target, prompt])?,
        p,
        |p, a| {
            let value = a[0];
            if value.is_true()? || (value.truthy()? && value.get(c"ok")?.is_true()?) {
                fields(
                    p,
                    &[
                        ("ok", flag(p, true)?),
                        ("target", p.get(c"target")?),
                        (
                            "created",
                            flag(
                                p,
                                p.get(c"rule")?
                                    .get(c"action")?
                                    .get(c"newSession")?
                                    .truthy()?,
                            )?,
                        ),
                    ],
                )
            } else {
                fields(
                    p,
                    &[
                        ("ok", flag(p, false)?),
                        ("target", p.get(c"target")?),
                        (
                            "error",
                            or(
                                if value.truthy()? {
                                    value.get(c"code")?
                                } else {
                                    value
                                },
                                text(p, "target busy or missing")?,
                            )?,
                        ),
                    ],
                )
            }
        },
    )
}

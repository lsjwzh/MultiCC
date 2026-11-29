//! Action continuations isolate action exceptions from persistence failures.
use super::{engine, engine_chains as chains, engine_rules as rules, util::*};
pub(super) fn execute<'a>(
    p: L<'a>,
    event: L<'a>,
    rule: L<'a>,
    owner: L<'a>,
    step: L<'a>,
    dry: bool,
) -> Result<L<'a>> {
    async_result(p, || {
        let dry = dry || eq(event.get(c"origin")?, "manual-test")?;
        let following = if rule.get(c"then")?.is_array()? {
            rule.get(c"then")?
        } else {
            array(p)?
        };
        let action = if step.is_number(0.)? {
            rule.get(c"action")?
        } else {
            following.get_key(num(p, step.number()? - 1.)?)?
        };
        let total = 1. + length(following)? as f64;
        let progress = if total > 1. {
            fields(
                p,
                &[("step", add_number(step, 1.)?), ("steps", num(p, total)?)],
            )?
        } else {
            obj(p)?
        };
        let run = root(p)?
            .get(c"actions")?
            .get(c"ACTIONS")?
            .get_key(action.get(c"kind")?)?;
        let label = cat(p, &[rule.get(c"id")?, text(p, ":")?, action.get(c"kind")?])?;
        let context = fields(
            p,
            &[
                ("state", p),
                ("event", event),
                ("rule", rule),
                ("owner", owner),
                ("step", step),
                ("dry", flag(p, dry)?),
                ("action", action),
                ("total", num(p, total)?),
                ("progress", progress),
                ("label", label),
            ],
        )?;
        let pending = async_result(p, || {
            run.call_plain(&[
                event,
                if step.is_number(0.)? {
                    rule
                } else {
                    copy(rule, &[("action", action)])?
                },
                p.get(c"ctx")?,
            ])
        })?;
        // Mark caught action failures, so only the original action's await is covered.
        let wrapped = then(pending, context, |p, a| fields(p, &[("outcome", a[0])]))?;
        let caught = recover(wrapped, context, |c, a| {
            let p = c.get(c"state")?;
            let rule = c.get(c"rule")?;
            engine::record(
                p,
                merged(
                    p,
                    &[
                        fields(
                            p,
                            &[
                                ("ruleId", rule.get(c"id")?),
                                ("kind", c.get(c"action")?.get(c"kind")?),
                                ("eventType", c.get(c"event")?.get(c"type")?),
                                ("ok", flag(p, false)?),
                                ("error", text(p, "action threw")?),
                            ],
                        )?,
                        c.get(c"progress")?,
                    ],
                )?,
            )?;
            engine::warn(
                p,
                "event_rule_action_failed",
                a[0],
                fields(p, &[("ruleId", rule.get(c"id")?)])?,
            )?;
            fields(p, &[("threw", flag(p, true)?)])
        })?;
        then(caught, context, finish)
    })
}
fn finish<'a>(c: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let p = c.get(c"state")?;
    if a[0].get(c"threw")?.truthy()? {
        return fields(p, &[("ok", flag(p, false)?)]);
    }
    let outcome = a[0].get(c"outcome")?;
    let event = c.get(c"event")?;
    let rule = c.get(c"rule")?;
    let action = c.get(c"action")?;
    let step = c.get(c"step")?;
    let progress = c.get(c"progress")?;
    let owner = c.get(c"owner")?;
    let inject = eq(action.get(c"kind")?, "inject-prompt")?;
    if step.number()? > 0. && inject && eq(outcome.get(c"error")?, "target_busy")? {
        engine::record(
            p,
            merged(
                p,
                &[
                    fields(
                        p,
                        &[
                            ("ruleId", rule.get(c"id")?),
                            ("kind", action.get(c"kind")?),
                            ("eventType", event.get(c"type")?),
                            ("ok", flag(p, false)?),
                            ("error", text(p, "chain waiting: target busy")?),
                        ],
                    )?,
                    progress,
                ],
            )?,
        )?;
        // The legacy busy retry parks without the dry flag; preserve that contract.
        chains::park(
            p,
            or(outcome.get(c"target")?, event.get(c"sessionId")?)?,
            rule,
            owner,
            step,
            "inject",
            false,
        )?;
        return Ok(outcome);
    }
    let entry = fields(
        p,
        &[
            ("ruleId", rule.get(c"id")?),
            ("kind", action.get(c"kind")?),
            ("eventType", event.get(c"type")?),
            ("ok", outcome.get(c"ok")?),
            ("error", or(outcome.get(c"error")?, null(p)?)?),
        ],
    )?;
    if !outcome.get(c"deliveryId")?.nullish()? {
        entry.set(c"deliveryId", outcome.get(c"deliveryId")?)?;
    }
    engine::record(p, merged(p, &[entry, progress])?)?;
    if inject && outcome.get(c"ok")?.truthy()? {
        put(
            p.get(c"selfInjected")?,
            outcome.get(c"target")?,
            rule.get(c"id")?,
        )?;
    }
    call(
        p.get(c"hub")?,
        c"emit",
        &[
            text(p, "trigger.fired")?,
            event.get(c"sessionId")?,
            merged(
                p,
                &[
                    fields(
                        p,
                        &[
                            ("ruleId", rule.get(c"id")?),
                            ("actionKind", action.get(c"kind")?),
                            ("ok", outcome.get(c"ok")?),
                            ("cause", event.get(c"type")?),
                        ],
                    )?,
                    progress,
                ],
            )?,
            fields(
                p,
                &[
                    ("depth", add_number(event.get(c"depth")?, 1.)?),
                    ("origin", c.get(c"label")?),
                ],
            )?,
        ],
    )?;
    let dry = c.get(c"dry")?.is_true()?;
    let next = add_number(step, 1.)?;
    if outcome.get(c"ok")?.truthy()? && next.number()? < c.get(c"total")?.number()? {
        if inject {
            chains::park(p, outcome.get(c"target")?, rule, owner, next, "turn", dry)?;
        } else {
            return then(
                execute(p, event, rule, owner, next, dry)?,
                outcome,
                constant,
            );
        }
    } else if outcome.get(c"ok")?.truthy()? && rule.get(c"once")?.truthy()? && !dry {
        rules::consume(p, rule, owner, event)?;
    }
    Ok(outcome)
}

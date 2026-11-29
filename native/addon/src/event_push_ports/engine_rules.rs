//! Live rule storage, edits and one-shot consumption.
use super::{engine, engine_chains, util::*};
pub(super) fn find_in<'a>(rules: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let context = fields(rules, &[("id", id)])?;
    call(
        rules,
        c"find",
        &[function(context, "", 1, 1, |p, a| {
            flag(p, a[0].get(c"id")?.equals(p.get(c"id")?)?)
        })?],
    )
}
fn index<'a>(p: L<'a>, id: L<'a>) -> Result<f64> {
    let context = fields(p, &[("id", id)])?;
    call(
        p.get(c"rules")?,
        c"findIndex",
        &[function(context, "", 1, 1, |p, a| {
            flag(p, a[0].get(c"id")?.equals(p.get(c"id")?)?)
        })?],
    )?
    .number()
}
pub(super) fn load(p: L<'_>) -> Result<()> {
    p.set(c"loadFailed", flag(p, false)?)?;
    clear(p.get(c"chains")?)?;
    let loaded = (|| {
        let store = p.get(c"deps")?.get(c"store")?;
        let data = if store.truthy()? {
            call(store, c"read", &[])?
        } else {
            null(p)?
        };
        let rules = if data.truthy()? {
            data.get(c"rules")?
        } else {
            data
        };
        p.set(c"rules", if rules.is_array()? { rules } else { array(p)? })?;
        let chains = if data.truthy()? {
            data.get(c"chains")?
        } else {
            data
        };
        if chains.is_array()? {
            for i in 0..length(chains)? {
                let chain = chains.element(i)?;
                if !chain.truthy()?
                    || chain.get(c"sessionId")?.kind()? != sys::ValueType::napi_string
                    || chain.get(c"ruleId")?.kind()? != sys::ValueType::napi_string
                    || !integer(chain.get(c"index")?)?
                    || chain.get(c"index")?.number()? < 1.
                {
                    continue;
                }
                let rest = spread(chain)?;
                rest.delete(c"sessionId")?;
                put(
                    p.get(c"chains")?,
                    chain.get(c"sessionId")?,
                    merged(
                        p,
                        &[
                            fields(
                                p,
                                &[
                                    ("awaiting", text(p, "turn")?),
                                    ("sawTrigger", flag(p, false)?),
                                    ("sawOther", flag(p, false)?),
                                    ("since", now(p)?),
                                ],
                            )?,
                            rest,
                        ],
                    )?,
                )?;
            }
        }
        Ok(())
    })();
    if let Err(e) = loaded {
        caught_value(p, e)?;
        p.set(c"rules", array(p)?)?;
        p.set(c"loadFailed", flag(p, true)?)?;
    }
    Ok(())
}
pub(super) fn persist(p: L<'_>) -> Result<()> {
    let store = p.get(c"deps")?.get(c"store")?;
    if store.truthy()? {
        call(
            store,
            c"write",
            &[fields(
                p,
                &[
                    ("version", num(p, 1.)?),
                    ("rules", p.get(c"rules")?),
                    ("chains", engine_chains::pending(p)?),
                ],
            )?],
        )?;
    }
    Ok(())
}
pub(super) fn save(p: L<'_>, label: &str) -> Result<()> {
    let save = p.get(c"deps")?.get(c"saveBestEffort")?;
    if save.truthy()? {
        save.call_plain(&[text(p, label)?])?;
    }
    Ok(())
}
pub(super) fn live<'a>(p: L<'a>, id: L<'a>, owner: L<'a>) -> Result<L<'a>> {
    if !owner.truthy()? {
        return or(find_in(p.get(c"rules")?, id)?, null(p)?);
    }
    let persisted = get(p.get(c"sessions")?, owner)?;
    if persisted.truthy()? && persisted.get(c"triggers")?.is_array()? {
        or(find_in(persisted.get(c"triggers")?, id)?, null(p)?)
    } else {
        null(p)
    }
}
pub(super) fn consume<'a>(p: L<'a>, rule: L<'a>, owner: L<'a>, event: L<'a>) -> Result<bool> {
    let at = now(p)?;
    let current = live(p, rule.get(c"id")?, owner)?;
    if !current.truthy()? || !current.get(c"enabled")?.truthy()? {
        return Ok(false);
    }
    current.set(c"enabled", flag(p, false)?)?;
    current.set(c"firedAt", at)?;
    if owner.truthy()? {
        save(p, "runtime.event-rule-consumed")?;
    } else {
        persist(p)?;
    }
    if !rule.get(c"action")?.truthy()? || !eq(rule.get(c"action")?.get(c"kind")?, "notify")? {
        p.catch(|| {
            let name = call(string(or(rule.get(c"name")?, text(p, "")?)?)?, c"trim", &[])?;
            let label = if name.truthy()? {
                name
            } else {
                cat(
                    p,
                    &[
                        join(or(rule.get(c"on")?, array(p)?)?, ", ")?,
                        text(p, " → ")?,
                        or(
                            if rule.get(c"action")?.truthy()? {
                                rule.get(c"action")?.get(c"kind")?
                            } else {
                                rule.get(c"action")?
                            },
                            text(p, "action")?,
                        )?,
                    ],
                )?
            };
            call(
                p.get(c"ctx")?,
                c"notify",
                &[
                    or(
                        if event.truthy()? {
                            event.get(c"sessionId")?
                        } else {
                            event
                        },
                        or(owner, text(p, "events")?)?,
                    )?,
                    text(p, "succeeded")?,
                    cat(p, &[text(p, "一次性钩子已触发并自动关闭：")?, label])?,
                ],
            )
        })?;
    }
    Ok(true)
}
pub(super) fn for_event<'a>(p: L<'a>, event: L<'a>) -> Result<L<'a>> {
    let out = array(p)?;
    p.get(c"rules")?.for_each(|rule| {
        if rule.get(c"enabled")?.truthy()? {
            push(out, fields(p, &[("rule", rule), ("owner", null(p)?)])?)?;
        }
        Ok(())
    })?;
    let persisted = if event.get(c"sessionId")?.truthy()? {
        get(p.get(c"sessions")?, event.get(c"sessionId")?)?
    } else {
        null(p)?
    };
    if persisted.truthy()? && persisted.get(c"triggers")?.is_array()? {
        persisted.get(c"triggers")?.for_each(|trigger| {
            if trigger.get(c"enabled")?.truthy()? && eq(trigger.get(c"type")?, "event")? {
                push(
                    out,
                    fields(p, &[("rule", trigger), ("owner", event.get(c"sessionId")?)])?,
                )?;
            }
            Ok(())
        })?;
    }
    Ok(out)
}
fn validate<'a>(p: L<'a>, body: L<'a>, iso: L<'a>) -> Result<L<'a>> {
    let v = call(
        engine::policy(p)?,
        c"validateEventRule",
        &[
            body,
            fields(
                p,
                &[
                    ("idFactory", p.get(c"idFactory")?),
                    ("nowIso", iso),
                    ("scope", text(p, "global")?),
                ],
            )?,
        ],
    )?;
    if v.get(c"error")?.truthy()? {
        return Ok(v);
    }
    let error = call(
        engine::policy(p)?,
        c"channelProblem",
        &[v.get(c"rule")?, p.get(c"checkChannelTarget")?],
    )?;
    if error.truthy()? {
        fields(p, &[("error", error)])
    } else {
        Ok(v)
    }
}
pub(super) fn add<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    if length(p.get(c"rules")?)? >= 100 {
        return fields(p, &[("error", text(p, "too many global rules")?)]);
    }
    let v = validate(p, a[0], function(p, "nowIso", 0, 0, |p, _| iso(now(p)?))?)?;
    if v.get(c"error")?.truthy()? {
        return Ok(v);
    }
    push(p.get(c"rules")?, v.get(c"rule")?)?;
    persist(p)?;
    Ok(v)
}
pub(super) fn update<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let i = index(p, a[0])?;
    if i < 0. {
        return fields(
            p,
            &[("error", text(p, "not found")?), ("status", num(p, 404.)?)],
        );
    }
    let current = p.get(c"rules")?.element(i as u32)?;
    let state = fields(p, &[("state", p), ("index", num(p, i)?)])?;
    let iso = function(state, "nowIso", 0, 0, |p, _| {
        p.get(c"state")?
            .get(c"rules")?
            .element(p.get(c"index")?.number()? as u32)?
            .get(c"createdAt")
    })?;
    let v = validate(p, copy(merged(p, &[current, a[1]])?, &[("id", a[0])])?, iso)?;
    if v.get(c"error")?.truthy()? {
        return Ok(v);
    }
    let current = p.get(c"rules")?.element(i as u32)?;
    let rule = v.get(c"rule")?;
    rule.set(c"lastFiredAt", current.get(c"lastFiredAt")?)?;
    if current.get(c"firedAt")?.truthy()? {
        rule.set(c"firedAt", current.get(c"firedAt")?)?;
    }
    p.get(c"rules")?.set_key(num(p, i)?, rule)?;
    persist(p)?;
    Ok(v)
}
pub(super) fn find<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let i = index(p, a[0])?;
    if i < 0. {
        null(p)
    } else {
        spread(p.get(c"rules")?.element(i as u32)?)
    }
}
pub(super) fn replace_global<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let i = index(p, a[0])?;
    if i < 0. {
        return flag(p, false);
    }
    p.get(c"rules")?.set_key(num(p, i)?, a[1])?;
    persist(p)?;
    flag(p, true)
}
pub(super) fn remove<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let old = p.get(c"rules")?;
    let next = array(p)?;
    old.for_each(|r| {
        if !r.get(c"id")?.equals(a[0])? {
            push(next, r)?;
        }
        Ok(())
    })?;
    if length(next)? == length(old)? {
        return flag(p, false);
    }
    p.set(c"rules", next)?;
    persist(p)?;
    flag(p, true)
}
pub(super) fn usage(p: L<'_>) -> Result<L<'_>> {
    let out = array(p)?;
    let add = |rule: L<'_>, owner: L<'_>| -> Result<()> {
        if !rule.truthy()? || !rule.get(c"enabled")?.truthy()? {
            return Ok(());
        }
        call(engine::policy(p)?, c"channelActions", &[rule])?.for_each(|action| {
            push(
                out,
                fields(
                    p,
                    &[
                        ("plugin", action.get(c"plugin")?),
                        ("target", action.get(c"target")?),
                        ("kind", text(p, "hook")?),
                        ("source", rule.get(c"id")?),
                        ("owner", owner),
                    ],
                )?,
            )
        })
    };
    p.get(c"rules")?.for_each(|r| add(r, null(p)?))?;
    p.get(c"sessions")?.for_each(|row| {
        let record = row.element(1)?;
        let triggers = if record.truthy()? {
            record.get(c"triggers")?
        } else {
            record
        };
        if triggers.is_array()? {
            triggers.for_each(|t| {
                if eq(t.get(c"type")?, "event")? {
                    add(t, row.element(0)?)?;
                }
                Ok(())
            })?;
        }
        Ok(())
    })?;
    Ok(out)
}
pub(super) fn list_all<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let last = map(p)?;
    p.get(c"results")?
        .for_each(|r| put(last, r.get(c"ruleId")?, r))?;
    let out = array(p)?;
    let view = |rule: L<'_>, owner: L<'_>, label: L<'_>| -> Result<()> {
        push(
            out,
            fields(
                p,
                &[
                    (
                        "scope",
                        text(p, if owner.truthy()? { "session" } else { "global" })?,
                    ),
                    ("sessionId", or(owner, null(p)?)?),
                    ("sessionLabel", or(label, null(p)?)?),
                    ("rule", spread(rule)?),
                    ("lastRun", or(get(last, rule.get(c"id")?)?, null(p)?)?),
                ],
            )?,
        )
    };
    p.get(c"rules")?.for_each(|r| view(r, null(p)?, null(p)?))?;
    p.get(c"sessions")?.for_each(|row| {
        let record = row.element(1)?;
        let triggers = record.get(c"triggers")?;
        if triggers.is_array()? {
            triggers.for_each(|t| {
                if eq(t.get(c"type")?, "event")? {
                    view(
                        t,
                        row.element(0)?,
                        or(record.get(c"label")?, row.element(0)?)?,
                    )?;
                }
                Ok(())
            })?;
        }
        Ok(())
    })?;
    Ok(out)
}

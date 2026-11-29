//! Event rule ownership, injected effect defaults and synchronous event handling.
use super::{engine_chains as chains, engine_rules as rules, engine_run, util::*};
pub(super) fn policy(p: L<'_>) -> Result<L<'_>> {
    root(p)?.get(c"eventPolicy")?.get(c"rules")
}
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    let out = methods(p, &[("createEventRuleEngine", 1, |p, a| create(p, a[0]))])?;
    for (key, v) in [
        (c"MAX_FANOUT", 20.),
        (c"MAX_DEPTH", 2.),
        (c"CHAIN_STEP_TIMEOUT_MS", 21600000.),
    ] {
        out.set(key, num(p, v)?)?;
    }
    Ok(out)
}
pub(super) fn create<'a>(p: L<'a>, deps: L<'a>) -> Result<L<'a>> {
    let hub = deps.get(c"hub")?;
    let sessions = deps.get(c"persistedSessions")?;
    if !hub.truthy()? || !callable(hub.get(c"subscribe")?)? {
        return Err(p.type_error("event engine dependency missing: hub"));
    }
    let map_type = p.global()?.get(c"Map")?;
    if !call(
        map_type.get_key(p.global()?.get(c"Symbol")?.get(c"hasInstance")?)?,
        c"call",
        &[map_type, sessions],
    )?
    .truthy()?
    {
        return Err(p.type_error("event engine dependency missing: persistedSessions"));
    }
    let clock = callable_default(deps.get(c"now")?, p.global()?.get(c"Date")?.get(c"now")?)?;
    let ctx = fields(p, &[("now", clock)])?;
    for name in [c"notify", c"injectPrompt"] {
        ctx.set(
            name,
            or(
                deps.get(name)?,
                function(p, "", 0, 0, |p, _| flag(p, false))?,
            )?,
        )?;
    }
    for name in [c"sessionInfo", c"resolveSecret"] {
        ctx.set(
            name,
            or(deps.get(name)?, function(p, "", 0, 0, |p, _| null(p))?)?,
        )?;
    }
    ctx.set(
        c"createSession",
        or(
            deps.get(c"createSession")?,
            function(p, "", 0, 0, |p, _| {
                async_result(p, || {
                    Err(error_value(p, "no session factory")?.throw_error())
                })
            })?,
        )?,
    )?;
    ctx.set(
        c"lookup",
        or(
            deps.get(c"lookup")?,
            function(p, "", 0, 0, |p, _| async_result(p, || array(p)))?,
        )?,
    )?;
    ctx.set(
        c"httpPost",
        or(
            deps.get(c"httpPost")?,
            function(p, "", 0, 0, |p, _| {
                async_result(p, || {
                    let error = error_value(p, "no transport")?;
                    error.set(c"code", text(p, "NO_TRANSPORT")?)?;
                    Err(error.throw_error())
                })
            })?,
        )?,
    )?;
    ctx.set(
        c"sleep",
        or(
            deps.get(c"sleep")?,
            function(p, "", 1, 1, |p, a| promise_after(p, a[0]))?,
        )?,
    )?;
    ctx.set(
        c"allowPrivateWebhooks",
        flag(p, deps.get(c"allowPrivateWebhooks")?.is_true()?)?,
    )?;
    ctx.set(
        c"deliverChannel",
        or(
            deps.get(c"deliverChannel")?,
            function(p, "", 2, 2, |p, a| call(registry(p)?, c"deliver", a))?,
        )?,
    )?;
    let state = fields(
        p,
        &[
            ("ports", root(p)?),
            ("deps", deps),
            ("hub", hub),
            ("sessions", sessions),
            ("now", clock),
            (
                "logger",
                or(deps.get(c"logger")?, p.global()?.get(c"console")?)?,
            ),
            (
                "idFactory",
                or(
                    deps.get(c"idFactory")?,
                    function(p, "", 0, 0, |p, _| uuid(p))?,
                )?,
            ),
            ("ctx", ctx),
            (
                "checkChannelTarget",
                or(
                    deps.get(c"checkChannelTarget")?,
                    registry(p)?.get(c"checkTarget")?,
                )?,
            ),
            ("rules", array(p)?),
            ("lastFired", map(p)?),
            ("selfInjected", map(p)?),
            ("chains", map(p)?),
            ("results", array(p)?),
            ("unsubscribe", null(p)?),
            ("stopUsage", null(p)?),
            ("loadFailed", flag(p, false)?),
        ],
    )?;
    methods(
        state,
        &[
            ("start", 0, start),
            ("stop", 0, stop),
            ("load", 0, |p, _| {
                rules::load(p)?;
                undef(p)
            }),
            ("addGlobal", 1, rules::add),
            ("updateGlobal", 2, rules::update),
            ("removeGlobal", 1, rules::remove),
            ("insertGlobal", 1, |p, a| {
                push(p.get(c"rules")?, a[0])?;
                rules::persist(p)?;
                undef(p)
            }),
            ("findGlobal", 1, rules::find),
            ("replaceGlobal", 2, rules::replace_global),
            ("listGlobal", 0, |p, _| {
                let out = array(p)?;
                p.get(c"rules")?.for_each(|r| push(out, spread(r)?))?;
                Ok(out)
            }),
            ("listAll", 0, rules::list_all),
            ("recentResults", 0, |p, _| {
                slice(p.get(c"results")?, 0., None)
            }),
            ("pendingChains", 0, |p, _| chains::pending(p)),
            ("handle", 1, |p, a| {
                handle(p, a[0])?;
                undef(p)
            }),
            ("forgetSession", 1, |p, a| {
                delete(p.get(c"selfInjected")?, a[0])?;
                if delete(p.get(c"chains")?, a[0])? {
                    chains::persist(p)?;
                }
                undef(p)
            }),
        ],
    )?
    .freeze()
}
fn start<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    if p.get(c"unsubscribe")?.truthy()? {
        return flag(p, false);
    }
    rules::load(p)?;
    p.set(
        c"unsubscribe",
        call(
            p.get(c"hub")?,
            c"subscribe",
            &[function(p, "onEvent", 1, 1, |p, a| {
                handle(p, a[0])?;
                undef(p)
            })?],
        )?,
    )?;
    if !p.get(c"stopUsage")?.truthy()? {
        p.set(
            c"stopUsage",
            call(
                registry(p)?,
                c"addUsageSource",
                &[function(p, "channelUsage", 0, 0, |p, _| rules::usage(p))?],
            )?,
        )?;
    }
    flag(p, true)
}
fn stop<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    for key in [c"unsubscribe", c"stopUsage"] {
        if p.get(key)?.truthy()? {
            p.get(key)?.call_plain(&[])?;
            p.set(key, null(p)?)?;
        }
    }
    for key in [c"lastFired", c"selfInjected", c"chains"] {
        clear(p.get(key)?)?;
    }
    undef(p)
}
pub(super) fn record<'a>(p: L<'a>, entry: L<'a>) -> Result<()> {
    let rows = p.get(c"results")?;
    push(rows, merged(p, &[fields(p, &[("ts", now(p)?)])?, entry])?)?;
    if length(rows)? > 100 {
        call(rows, c"shift", &[])?;
    }
    Ok(())
}
pub(super) fn warn<'a>(p: L<'a>, label: &str, error: L<'a>, extra: L<'a>) -> Result<()> {
    p.catch(|| {
        let logger = p.get(c"logger")?;
        if logger.get(c"warn")?.truthy()? {
            let message = or(
                if error.truthy()? {
                    error.get(c"message")?
                } else {
                    error
                },
                error,
            )?;
            call(
                logger,
                c"warn",
                &[
                    text(p, label)?,
                    copy(
                        extra,
                        &[("error", slice(string(message)?, 0., Some(120.))?)],
                    )?,
                ],
            )?;
        }
        undef(p)
    })?;
    Ok(())
}
fn handle<'a>(p: L<'a>, event: L<'a>) -> Result<()> {
    if event.get(c"depth")?.number()? >= 2. {
        return Ok(());
    }
    chains::sweep(p)?;
    let mut suppress = chains::advance(p, event)?;
    let sid = event.get(c"sessionId")?;
    if sid.truthy()? && chains::terminal(event.get(c"type")?)? && has(p.get(c"selfInjected")?, sid)?
    {
        delete(p.get(c"selfInjected")?, sid)?;
        suppress = true;
    }
    let candidates = rules::for_event(p, event)?;
    let mut count = 0;
    for i in 0..length(candidates)? {
        let row = candidates.element(i)?;
        let rule = row.get(c"rule")?;
        let owner = row.get(c"owner")?;
        let wants = if eq(event.get(c"type")?, "trigger.fired")? {
            contains(rule.get(c"on")?, text(p, "trigger.fired")?)?
        } else {
            call(
                root(p)?.get(c"eventPolicy")?.get(c"catalog")?,
                c"matchesAny",
                &[rule.get(c"on")?, event.get(c"type")?],
            )?
            .truthy()?
        };
        if !wants || !call(policy(p)?, c"matchesFilter", &[rule, event])?.truthy()? {
            continue;
        }
        let filter = rule.get(c"filter")?;
        if owner.truthy()?
            && filter.truthy()?
            && filter.get(c"sessionIds")?.truthy()?
            && !contains(filter.get(c"sessionIds")?, owner)?
        {
            continue;
        }
        if suppress && eq(rule.get(c"action")?.get(c"kind")?, "inject-prompt")? {
            continue;
        }
        let key = if owner.truthy()? {
            cat(p, &[rule.get(c"id")?, text(p, ":")?, owner])?
        } else {
            rule.get(c"id")?
        };
        let at = now(p)?;
        let last = p.get(c"lastFired")?;
        if rule.get(c"cooldownMs")?.number()? > 0.
            && has(last, key)?
            && at.number()? - get(last, key)?.number()? < rule.get(c"cooldownMs")?.number()?
        {
            continue;
        }
        count += 1;
        if count > 20 {
            record(
                p,
                fields(
                    p,
                    &[
                        ("ruleId", rule.get(c"id")?),
                        ("eventType", event.get(c"type")?),
                        ("ok", flag(p, false)?),
                        ("error", text(p, "fanout cap")?),
                    ],
                )?,
            )?;
            break;
        }
        put(last, key, at)?;
        if owner.truthy()? {
            let persisted = get(p.get(c"sessions")?, owner)?;
            let live = if persisted.truthy()? && persisted.get(c"triggers")?.truthy()? {
                rules::find_in(persisted.get(c"triggers")?, rule.get(c"id")?)?
            } else {
                null(p)?
            };
            if live.truthy()? {
                live.set(c"lastFiredAt", at)?;
                rules::save(p, "runtime.event-rule-fired")?;
            }
        } else {
            rule.set(c"lastFiredAt", at)?;
        }
        engine_run::execute(p, event, rule, owner, num(p, 0.)?, false)?;
    }
    Ok(())
}

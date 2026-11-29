//! Persisted follow-up actions, trigger lineage and bounded waiting chains.
use super::{engine, engine_rules as rules, engine_run, util::*};
pub(super) fn terminal(kind: L<'_>) -> Result<bool> {
    Ok(matches!(
        s(kind)?.as_str(),
        "task.finished" | "task.failed" | "task.waiting_user" | "task.waiting_background"
    ))
}
pub(super) fn pending(p: L<'_>) -> Result<L<'_>> {
    let out = array(p)?;
    p.get(c"chains")?.for_each(|row| {
        push(
            out,
            merged(
                p,
                &[
                    fields(p, &[("sessionId", row.element(0)?)])?,
                    row.element(1)?,
                ],
            )?,
        )
    })?;
    Ok(out)
}
pub(super) fn persist(p: L<'_>) -> Result<()> {
    if p.get(c"loadFailed")?.truthy()? {
        return Ok(());
    }
    if let Err(e) = rules::persist(p) {
        engine::warn(
            p,
            "event_chain_persist_failed",
            caught_value(p, e)?,
            obj(p)?,
        )?;
    }
    Ok(())
}
fn record_drop<'a>(p: L<'a>, chain: L<'a>, error: &str) -> Result<()> {
    engine::record(
        p,
        fields(
            p,
            &[
                ("ruleId", chain.get(c"ruleId")?),
                ("step", add_number(chain.get(c"index")?, 1.)?),
                ("ok", flag(p, false)?),
                ("error", text(p, error)?),
            ],
        )?,
    )
}
pub(super) fn park<'a>(
    p: L<'a>,
    sid: L<'a>,
    rule: L<'a>,
    owner: L<'a>,
    index: L<'a>,
    awaiting: &str,
    dry: bool,
) -> Result<()> {
    let chains = p.get(c"chains")?;
    let previous = get(chains, sid)?;
    if previous.truthy()?
        && (!previous.get(c"ruleId")?.equals(rule.get(c"id")?)?
            || !previous.get(c"index")?.equals(index)?)
    {
        record_drop(p, previous, "chain superseded")?;
    }
    delete(chains, sid)?;
    put(
        chains,
        sid,
        fields(
            p,
            &[
                ("ruleId", rule.get(c"id")?),
                ("owner", owner),
                ("index", index),
                ("since", now(p)?),
                ("awaiting", text(p, awaiting)?),
                ("sawTrigger", flag(p, false)?),
                ("sawOther", flag(p, false)?),
                ("dryRun", flag(p, dry)?),
            ],
        )?,
    )?;
    while size(chains)? > 200. {
        let row = call(call(chains, c"entries", &[])?, c"next", &[])?.get(c"value")?;
        delete(chains, row.element(0)?)?;
        record_drop(p, row.element(1)?, "chain dropped (too many pending)")?;
    }
    persist(p)
}
pub(super) fn sweep(p: L<'_>) -> Result<()> {
    let at = now(p)?;
    let mut changed = false;
    p.get(c"chains")?.for_each(|row| {
        let chain = row.element(1)?;
        if at.number()? - chain.get(c"since")?.number()? < 21600000. {
            return Ok(());
        }
        delete(p.get(c"chains")?, row.element(0)?)?;
        changed = true;
        record_drop(p, chain, "chain timed out")?;
        let rule = rules::live(p, chain.get(c"ruleId")?, chain.get(c"owner")?)?;
        if rule.truthy()? && rule.get(c"once")?.truthy()? && !chain.get(c"dryRun")?.is_true()? {
            rules::consume(p, rule, chain.get(c"owner")?, null(p)?)?;
        }
        Ok(())
    })?;
    if changed {
        persist(p)?;
    }
    Ok(())
}
pub(super) fn advance<'a>(p: L<'a>, event: L<'a>) -> Result<bool> {
    let sid = event.get(c"sessionId")?;
    let chain = if sid.truthy()? {
        get(p.get(c"chains")?, sid)?
    } else {
        null(p)?
    };
    if !chain.truthy()? {
        return Ok(false);
    }
    let kind = event.get(c"type")?;
    if eq(kind, "turn.completed")? {
        if !eq(chain.get(c"awaiting")?, "turn")? {
            return Ok(false);
        }
        chain.set(
            if eq(event.get(c"data")?.get(c"lineageKind")?, "trigger")? {
                c"sawTrigger"
            } else {
                c"sawOther"
            },
            flag(p, true)?,
        )?;
        persist(p)?;
        return Ok(false);
    }
    if !terminal(kind)? {
        return Ok(false);
    }
    if eq(chain.get(c"awaiting")?, "turn")?
        && chain.get(c"sawOther")?.truthy()?
        && !chain.get(c"sawTrigger")?.truthy()?
    {
        return Ok(false);
    }
    if eq(chain.get(c"awaiting")?, "inject")? && !eq(kind, "task.finished")? {
        return Ok(false);
    }
    let stop = eq(kind, "task.failed")? || eq(kind, "task.waiting_user")?;
    if !eq(kind, "task.finished")? && !stop {
        return Ok(true);
    }
    delete(p.get(c"chains")?, sid)?;
    persist(p)?;
    let stopped = fields(
        p,
        &[
            ("ruleId", chain.get(c"ruleId")?),
            ("eventType", kind),
            ("step", add_number(chain.get(c"index")?, 1.)?),
            ("ok", flag(p, false)?),
        ],
    )?;
    let rule = rules::live(p, chain.get(c"ruleId")?, chain.get(c"owner")?)?;
    if stop {
        engine::record(
            p,
            copy(
                stopped,
                &[("error", cat(p, &[text(p, "chain stopped: ")?, kind])?)],
            )?,
        )?;
        if rule.truthy()? && rule.get(c"once")?.truthy()? && !chain.get(c"dryRun")?.is_true()? {
            rules::consume(p, rule, chain.get(c"owner")?, event)?;
        }
        return Ok(true);
    }
    if !rule.truthy()?
        || !rule.get(c"enabled")?.truthy()?
        || !rule.get(c"then")?.is_array()?
        || chain.get(c"index")?.number()? > length(rule.get(c"then")?)? as f64
    {
        engine::record(
            p,
            copy(
                stopped,
                &[("error", text(p, "chain cancelled (rule changed)")?)],
            )?,
        )?;
        return Ok(true);
    }
    engine_run::execute(
        p,
        event,
        rule,
        chain.get(c"owner")?,
        chain.get(c"index")?,
        chain.get(c"dryRun")?.is_true()?,
    )?;
    Ok(true)
}

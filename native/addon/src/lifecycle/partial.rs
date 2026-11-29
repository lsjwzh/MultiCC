//! A partial checkpoint waits for durable appends and the history mutation queue
//! under one deadline. Outstanding writes retain their turn/runner references.
use super::host::{invoke, runtime};
use super::*;

fn warn(s: L<'_>, msg: &str) -> Result<()> {
    let log = s.get(c"log")?;
    if !log.get(c"warn")?.nullish()? {
        report(log, c"warn", msg)?;
    }
    Ok(())
}
fn confirmed<'a>(f: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    if !a[0].truthy()? {
        return flag(f, false);
    }
    let s = f.get(c"s")?;
    let cs = f.get(c"cs")?;
    let turn = f.get(c"turn")?;
    let runner = f.get(c"runner")?;
    if turn.truthy()?
        && runner.truthy()?
        && invoke(s, c"isCurrentTurnRunner", &[cs, turn, runner])?.truthy()?
    {
        let facts = fields(
            s,
            &[
                ("current", flag(s, true)?),
                ("persisted", flag(s, true)?),
                (
                    "checkpointKey",
                    invoke(s, c"assistantCheckpointKey", &[cs])?,
                ),
            ],
        )?;
        invoke(s, c"recordPartialCheckpoint", &[turn, runner, facts])?;
    }
    cs.assign(c"_resultSaved", flag(s, true)?)?;
    flag(s, true)
}
pub(super) fn flush<'a>(s: L<'a>, opts: L<'a>) -> Result<L<'a>> {
    let history = invoke(s, c"getChatHistoryRuntime", &[])?;
    if history.truthy()? {
        call(history, c"clearAllIncrementalSaves", &[])?;
    }
    let writes = array(s)?;
    runtime(s, c"chatSessions")?.for_each(|entry| {
        let (name, cs) = entry.iterator_pair()?;
        if !cs.truthy()? || cs.get(c"_resultSaved")?.truthy()? {
            return Ok(());
        }
        let content = cs.get(c"currentAssistantText")?;
        let tools = cs.get(c"currentToolCalls")?;
        let has_tools = tools.truthy()? && tools.get(c"length")?.truthy()?;
        if !(content.truthy()? && content.get(c"length")?.truthy()?) && !has_tools {
            return Ok(());
        }
        let f = fields(
            s,
            &[
                ("s", s),
                ("cs", cs),
                ("turn", cs.get(c"_activeTurn")?),
                ("runner", cs.get(c"_activeRunner")?),
            ],
        )?;
        let write = s.catch(|| {
            let message = fields(
                s,
                &[
                    ("role", text(s, "assistant")?),
                    ("content", fallback(content, "".into())?),
                    ("tools", if has_tools { tools } else { undef(s)? }),
                    ("cost", cs.get(c"currentCost")?),
                    ("ts", num(s, date_now(s)?)?),
                    ("partial", flag(s, true)?),
                ],
            )?;
            invoke(s, c"appendChatMessage", &[name, message])
        })?;
        if let Some(pending) = write {
            let saved = function(f, "", 1, 1, confirmed)?;
            let failed = function(s, "", 0, 0, |s, _| flag(s, false))?;
            let result = call(resolved(pending)?, c"then", &[saved, failed])?;
            call(writes, c"push", &[result])?;
        }
        Ok(())
    })?;
    let cap = s.get(c"partialCap")?.number()?;
    let timeout = opts
        .optional(c"timeoutMs")?
        .number_value()?
        .filter(|v| v.is_finite())
        .unwrap_or(cap);
    let deadline = opts.optional(c"deadline")?;
    let left = if deadline.nullish()? {
        f64::INFINITY
    } else {
        deadline.number()? - date_now(s)?
    };
    let budget = cap.min(timeout).min(left);
    if !(budget > 0.) {
        if writes.get(c"length")?.truthy()? {
            warn(
                s,
                "[multicc] shutdown partial flush skipped: no time left in the total budget",
            )?;
        }
        return num(s, 0.);
    }
    let f = fields(
        s,
        &[
            ("s", s),
            ("history", history),
            ("budget", num(s, budget)?),
            ("deadline", num(s, date_now(s)? + budget)?),
        ],
    )?;
    let writes_done = promise(s, c"allSettled", writes)?;
    let flushed = then(writes_done, f, |f, a| {
        let history = f.get(c"history")?;
        if !callable(history.optional(c"settle")?)? {
            return Ok(a[0]);
        }
        f.set(c"results", a[0])?;
        let work = call(history, c"settle", &[pick(f, &[c"deadline"])?])?;
        then(work, f, |f, a| {
            if a[0].is_false()? {
                warn(
                    f.get(c"s")?,
                    "[multicc] shutdown history queue did not drain",
                )?;
            }
            f.get(c"results")
        })
    })?;
    then(race_timeout(flushed, budget)?, f, |f, a| {
        let s = f.get(c"s")?;
        if a[0].is_string("timeout")? {
            warn(s,&format!("[multicc] shutdown partial flush exceeded {}ms — some writes may not have landed",
                f.get(c"budget")?.number()?.round()))?;
            return num(s, 0.);
        }
        let mut n = 0;
        a[0].for_each(|v| {
            if v.get(c"status")?.is_string("fulfilled")? && v.get(c"value")?.is_true()? {
                n += 1;
            }
            Ok(())
        })?;
        num(s, n.into())
    })
}

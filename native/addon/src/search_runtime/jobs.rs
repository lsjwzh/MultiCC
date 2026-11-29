use super::*;

fn done<'a>(s: L<'a>, summary: L<'a>) -> Result<()> {
    s.set(c"sweeps", add_number(s.get(c"sweeps")?, 1.)?)?;
    s.set(c"lastSweep", summary)?;
    s.set(c"indexedAt", now(s)?)
}
pub(super) fn queue_sweep(s: L<'_>, first: bool) -> Result<bool> {
    let corpus = s.get(c"corpus")?;
    if !corpus.truthy()? || s.get(c"sweepQueued")?.truthy()? {
        return Ok(false);
    }
    s.set(c"sweepQueued", flag(s, true)?)?;
    let ctx = fields(
        s,
        &[("state", s), ("first", flag(s, first)?), ("start", now(s)?)],
    )?;
    let steps = call(corpus, c"syncAllSteps", &[pick(s, &[c"quietMs"])?])?;
    let on_done = function(ctx, "onDone", 1, 1, |ctx, a| {
        let s = ctx.get(c"state")?;
        let summary = a[0];
        s.set(c"sweepQueued", flag(s, false)?)?;
        done(s, summary)?;
        if ctx.get(c"first")?.truthy()? {
            s.set(c"firstDone", flag(s, true)?)?;
            let logger = s.get(c"logger")?;
            let log = logger.optional(c"log")?;
            if !log.nullish()? {
                let msg = format!(
                    "search_index_ready: {} 个会话（新增 {}、未变 {}）、{} 块、耗时 {}ms",
                    super::s(summary.get(c"sessions")?)?,
                    super::s(summary.get(c"synced")?)?,
                    super::s(summary.get(c"skipped")?)?,
                    super::s(summary.get(c"chunks")?)?,
                    now(s)?.number()? - ctx.get(c"start")?.number()?
                );
                log.call(logger, &[text(s, &msg)?])?;
            }
        }
        undef(s)
    })?;
    let on_error = function(ctx, "onError", 1, 1, |ctx, a| {
        let s = ctx.get(c"state")?;
        s.set(c"sweepQueued", flag(s, false)?)?;
        if ctx.get(c"first")?.truthy()? {
            s.set(c"firstDone", flag(s, true)?)?
        }
        failure(s, "sweep_failed", a[0], None)?;
        undef(s)
    })?;
    call(
        s.get(c"runner")?,
        c"enqueue",
        &[
            steps,
            fields(s, &[("onDone", on_done), ("onError", on_error)])?,
        ],
    )?;
    Ok(true)
}
pub(super) fn background<'a>(s: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    flag(s, !warming(s)? && queue_sweep(s, false)?)
}
pub(super) fn sweep<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let force = with_default(default_object(a[0])?.get(c"force")?, flag(s, false)?)?;
    let corpus = s.get(c"corpus")?;
    if !corpus.truthy()? {
        return null(s);
    }
    if warming(s)? {
        return fields(s, &[("skipped", text(s, "warming")?)]);
    }
    let work = || {
        let summary = call(corpus, c"syncAll", &[fields(s, &[("force", force)])?])?;
        done(s, summary)?;
        Ok(summary)
    };
    match work() {
        Ok(v) => Ok(v),
        Err(e) => {
            failure(s, "sweep_failed", caught_value(s, e)?, None)?;
            null(s)
        }
    }
}
fn queue_session<'a>(s: L<'a>, id: L<'a>) -> Result<()> {
    let queued = s.get(c"queued")?;
    if has(queued, id)? {
        return Ok(());
    }
    call(queued, c"add", &[id])?;
    let ctx = fields(s, &[("state", s), ("id", id)])?;
    let steps = call(s.get(c"corpus")?, c"syncSessionSteps", &[id])?;
    let done = function(ctx, "onDone", 0, 0, |ctx, _| {
        delete(ctx.get(c"state")?.get(c"queued")?, ctx.get(c"id")?)?;
        undef(ctx)
    })?;
    let err = function(ctx, "onError", 1, 1, |ctx, a| {
        let s = ctx.get(c"state")?;
        let id = ctx.get(c"id")?;
        delete(s.get(c"queued")?, id)?;
        failure(
            s,
            "sync_failed",
            a[0],
            Some(fields(s, &[("sessionId", id)])?),
        )?;
        undef(s)
    })?;
    call(
        s.get(c"runner")?,
        c"enqueue",
        &[
            steps,
            fields(
                s,
                &[
                    ("front", flag(s, true)?),
                    ("onDone", done),
                    ("onError", err),
                ],
            )?,
        ],
    )?;
    Ok(())
}
pub(super) fn sync<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let corpus = s.get(c"corpus")?;
    if !corpus.truthy()? || !a[0].truthy()? {
        return null(s);
    }
    let id = string(a[0])?;
    let work = || {
        let result = call(
            corpus,
            c"syncSession",
            &[id, fields(s, &[("maxBytes", s.get(c"inline")?)])?],
        )?;
        if result.optional(c"deferred")?.truthy()? {
            queue_session(s, id)?;
        }
        Ok(result)
    };
    match work() {
        Ok(v) => Ok(v),
        Err(e) => {
            failure(
                s,
                "sync_failed",
                caught_value(s, e)?,
                Some(fields(s, &[("sessionId", id)])?),
            )?;
            null(s)
        }
    }
}

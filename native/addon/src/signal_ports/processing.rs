//! Dead-runner recovery requires two observations and preserves recovered questions.
use super::{util::*, watchdog as w};
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    let out = defaulted_methods(p, &[("createProcessingWatchdog", 0, 1, create)])?;
    out.set(c"PROCESS_WATCHDOG_INTERVAL_MS", num(p, 5000.)?)?;
    out.set(c"PROCESS_WATCHDOG_START_GRACE_MS", num(p, 12000.)?)?;
    out.set(c"PROCESS_WATCHDOG_DEAD_CONFIRM_MS", num(p, 5000.)?)?;
    Ok(out)
}
fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let d = default_object(a[0])?;
    w::validate(
        d,
        "processing-watchdog",
        &[
            "listRecords",
            "getTaskState",
            "getChatSession",
            "getStreamStatus",
            "getPreparation",
            "getSchedulerStatus",
            "isPidAlive",
            "cancelTurn",
        ],
    )?;
    let p = w::base(p, d, "processing_watchdog_session_failed")?;
    p.set(c"startGraceMs", w::limit(d, c"startGraceMs", 0., 12000.)?)?;
    p.set(c"deadConfirmMs", w::limit(d, c"deadConfirmMs", 0., 5000.)?)?;
    freeze(w::exported(
        p,
        |p, a| async_result(p, || inspect(w::frame(p, a)?)),
        true,
    )?)
}
fn inspect(p: L<'_>) -> Result<L<'_>> {
    let d = p.get(c"deps")?;
    let id = p.get(c"id")?;
    let task = or(call(d, c"getTaskState", &[p.get(c"record")?])?, obj(p)?)?;
    if !call(
        root(p)?.get(c"vocab")?,
        c"isProcessingLetter",
        &[task.get(c"classifyState")?],
    )?
    .truthy()?
    {
        return w::cleared(p, "skip", "not_processing");
    }
    if task.get(c"cancelledAt")?.truthy()? {
        return w::cleared(p, "skip", "already_cancelled");
    }
    let entered = or(
        task.get(c"classifyUpdatedAt")?,
        or(task.get(c"startedAt")?, num(p, 0.)?)?,
    )?
    .number()?;
    if entered > 0. && p.get(c"at")?.number()? - entered < p.get(c"startGraceMs")?.number()? {
        return w::cleared(p, "skip", "start_grace");
    }
    call(
        async_result(p, || call(d, c"getSchedulerStatus", &[id]))?,
        c"then",
        &[
            function(p, "", 1, 1, |p, a| {
                after_scheduler(copy(p, &[("scheduler", a[0])])?)
            })?,
            function(p, "", 1, 1, |p, _| {
                w::cleared(p, "skip", "scheduler_unavailable")
            })?,
        ],
    )
}
fn after_scheduler(p: L<'_>) -> Result<L<'_>> {
    let d = p.get(c"deps")?;
    let id = p.get(c"id")?;
    let scheduler = p.get(c"scheduler")?;
    let orphan = eq(scheduler.optional(c"state")?, "frozen")?
        && eq(scheduler.get(c"freezeReason")?, "classify_running")?;
    if scheduler.truthy()?
        && (eq(scheduler.get(c"state")?, "assessing")? || eq(scheduler.get(c"state")?, "frozen")?)
        && !orphan
    {
        return w::cleared(p, "skip", "awaiting_classify");
    }
    let prep = or(call(d, c"getPreparation", &[id])?, obj(p)?)?;
    if prep.get(c"phase")?.truthy()? && !eq(prep.get(c"phase")?, "idle")? {
        w::clear_suspect(p, id)?;
        return w::row(
            p,
            "alive",
            cat(p, &[text(p, "preparation_")?, prep.get(c"phase")?])?,
        );
    }
    let chat = or(call(d, c"getChatSession", &[id])?, null(p)?)?;
    let stream = or(call(d, c"getStreamStatus", &[id])?, null(p)?)?;
    let child = chat.optional(c"claudeProc")?;
    let child_alive = child.truthy()?
        && !child.get(c"killed")?.is_true()?
        && child.get(c"exitCode")?.equals(null(p)?)?
        && child.get(c"signalCode")?.nullish()?
        && integer(child.get(c"pid")?)?
        && child.get(c"pid")?.number()? > 0.
        && call(d, c"isPidAlive", &[child.get(c"pid")?])?.truthy()?;
    let stream_alive = stream.optional(c"busy")?.truthy()?
        && stream.optional(c"alive")?.truthy()?
        && integer(stream.get(c"pid")?)?
        && call(d, c"isPidAlive", &[stream.get(c"pid")?])?.truthy()?;
    if child_alive || stream_alive {
        return w::cleared(
            p,
            "alive",
            if child_alive {
                "child_process"
            } else {
                "persistent_stream"
            },
        );
    }
    let first = get(p.get(c"suspects")?, id)?;
    if first.nullish()? {
        put(p.get(c"suspects")?, id, p.get(c"at")?)?;
        return w::outcome(p, "suspect", "no_live_runner");
    }
    if p.get(c"at")?.number()? - first.number()? < p.get(c"deadConfirmMs")?.number()? {
        return w::outcome(p, "suspect", "confirming_dead_runner");
    }
    w::clear_suspect(p, id)?;
    if orphan && callable(d.get(c"settleRecoveredQuestion")?)? {
        return then(call(d, c"settleRecoveredQuestion", &[id])?, p, |p, a| {
            if a[0].optional(c"ok")?.truthy()? {
                w::warn(
                    p,
                    "processing_watchdog_settled_recovered_question",
                    fields(
                        p,
                        &[
                            ("sessionId", p.get(c"id")?),
                            ("requestId", or(a[0].get(c"requestId")?, null(p)?)?),
                        ],
                    )?,
                )?;
                let out = w::outcome(p, "settled_waiting", "recovered_pending_question")?;
                out.set(c"result", a[0])?;
                Ok(out)
            } else {
                cancel(p)
            }
        });
    }
    cancel(p)
}
fn cancel(p: L<'_>) -> Result<L<'_>> {
    then(
        call(
            p.get(c"deps")?,
            c"cancelTurn",
            &[
                p.get(c"id")?,
                fields(
                    p,
                    &[
                        ("reason", text(p, "process_watchdog")?),
                        ("killReason", text(p, "process_watchdog")?),
                        ("source", text(p, "process_watchdog")?),
                    ],
                )?,
            ],
        )?,
        p,
        |p, a| {
            w::warn(
                p,
                "processing_watchdog_cancelled_dead_turn",
                fields(
                    p,
                    &[
                        ("sessionId", p.get(c"id")?),
                        (
                            "schedulerState",
                            or(p.get(c"scheduler")?.optional(c"state")?, null(p)?)?,
                        ),
                        ("result", w::result_code(a[0])?),
                    ],
                )?,
            )?;
            let out = w::outcome(p, "cancelled", "dead_runner")?;
            out.set(c"result", a[0])?;
            Ok(out)
        },
    )
}

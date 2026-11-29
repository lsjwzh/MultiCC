//! This asks whether there is a STREAM in flight, not whether teardown owns a runner.
//! Negative evidence is observe-only unless autoCancel is explicitly true.
use super::{util::*, watchdog as w};
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    let out = defaulted_methods(p, &[("createStalledTurnRecovery", 0, 1, create)])?;
    out.set(c"STALLED_RECOVERY_INTERVAL_MS", num(p, 30000.)?)?;
    out.set(c"STALLED_RECOVERY_CONFIRMATIONS", num(p, 2.)?)?;
    out.set(c"STALLED_RECOVERY_COOLDOWN_MS", num(p, 120000.)?)?;
    Ok(out)
}
fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let d = default_object(a[0])?;
    w::validate(
        d,
        "stalled-turn-recovery",
        &[
            "listRecords",
            "getTaskState",
            "getChatSession",
            "getStreamStatus",
            "assessLiveness",
            "cancelTurn",
        ],
    )?;
    if !d.get(c"getTurnStatus")?.nullish()? {
        w::validate(d, "stalled-turn-recovery", &["getTurnStatus"])?;
    }
    let p = w::base(p, d, "stalled_recovery_session_failed")?;
    let silence = d.get(c"stallSilentMs")?.number()?;
    let grace = d.get(c"startingGraceMs")?.number()?;
    p.set(
        c"stallSilentMs",
        num(
            p,
            if silence.is_finite() && silence > 0. {
                silence
            } else {
                180000.
            },
        )?,
    )?;
    p.set(
        c"startingGraceMs",
        num(
            p,
            if grace.is_finite() {
                grace.max(0.)
            } else {
                120000.
            },
        )?,
    )?;
    p.set(c"confirmations", w::limit(d, c"confirmations", 1., 2.)?)?;
    p.set(c"cooldownMs", w::limit(d, c"cooldownMs", 0., 120000.)?)?;
    p.set(c"autoCancel", flag(p, d.get(c"autoCancel")?.is_true()?)?)?;
    p.set(c"cooldowns", map(p)?)?;
    freeze(w::exported(
        p,
        |p, a| async_result(p, || inspect(w::frame(p, a)?)),
        true,
    )?)
}
fn inspect(p: L<'_>) -> Result<L<'_>> {
    let d = p.get(c"deps")?;
    let id = p.get(c"id")?;
    let at = p.get(c"at")?;
    let until = get(p.get(c"cooldowns")?, id)?;
    if !until.nullish()? {
        if at.number()? < until.number()? {
            return w::outcome(p, "skip", "recovery_cooldown");
        }
        delete(p.get(c"cooldowns")?, id)?;
    }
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
    let cs = or(call(d, c"getChatSession", &[id])?, null(p)?)?;
    let stream = or(call(d, c"getStreamStatus", &[id])?, null(p)?)?;
    if !(cs.truthy()? && cs.get(c"isStreaming")?.truthy()?)
        && !(stream.truthy()? && stream.get(c"busy")?.truthy()?)
    {
        return w::cleared(p, "skip", "no_inflight_turn");
    }
    let status = if callable(d.get(c"getTurnStatus")?)? {
        match call(d, c"getTurnStatus", &[id]) {
            Ok(v) => or(v, null(p)?)?,
            Err(e) => {
                caught_value(p, e)?;
                null(p)?
            }
        }
    } else {
        null(p)?
    };
    let phase = if status.truthy()? && status.get(c"phase")?.truthy()? {
        status.get(c"phase")?
    } else {
        null(p)?
    };
    let starting = eq(phase, "starting")?;
    let threshold = p.get(c"stallSilentMs")?.number()?
        + if starting {
            p.get(c"startingGraceMs")?.number()?
        } else {
            0.
        };
    let last = if cs.truthy()? && finite(cs.get(c"lastStreamAt")?)? {
        cs.get(c"lastStreamAt")?
    } else {
        null(p)?
    };
    let silent = if last.nullish()? {
        null(p)?
    } else {
        js_max(p, num(p, 0.)?, num(p, at.number()? - last.number()?)?)?
    };
    if silent.nullish()? || silent.number()? < threshold {
        return w::cleared(
            p,
            "skip",
            if starting {
                "starting_grace"
            } else {
                "below_stall_threshold"
            },
        );
    }
    let state = copy(p, &[("phase", phase), ("silent", silent)])?;
    call(
        async_result(p, || call(d, c"assessLiveness", &[id]))?,
        c"then",
        &[
            function(state, "", 1, 1, after_assess)?,
            function(state, "", 1, 1, |p, a| {
                w::warn(
                    p,
                    "stalled_recovery_assess_failed",
                    w::error_detail(p, a[0])?,
                )?;
                w::outcome(p, "skip", "assess_failed")
            })?,
        ],
    )
}
fn after_assess<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let v = a[0];
    let id = p.get(c"id")?;
    if !v.truthy()? || !eq(v.get(c"state")?, "stalled")? {
        w::clear_suspect(p, id)?;
        return w::row(
            p,
            "watching",
            or(v.optional(c"state")?, text(p, "unknown")?)?,
        );
    }
    let suspect = get(p.get(c"suspects")?, id)?;
    let count = if suspect.truthy()? {
        add_number(suspect.get(c"count")?, 1.)?
    } else {
        num(p, 1.)?
    };
    put(
        p.get(c"suspects")?,
        id,
        fields(
            p,
            &[
                ("count", count),
                ("reason", v.get(c"reason")?),
                (
                    "firstAt",
                    coalesce(suspect.optional(c"firstAt")?, p.get(c"at")?)?,
                ),
            ],
        )?,
    )?;
    if count.number()? < p.get(c"confirmations")?.number()? {
        let out = w::row(p, "confirming", v.get(c"reason")?)?;
        out.set(c"count", count)?;
        return Ok(out);
    }
    w::clear_suspect(p, id)?;
    put(
        p.get(c"cooldowns")?,
        id,
        add_number(p.get(c"at")?, p.get(c"cooldownMs")?.number()?)?,
    )?;
    let details = fields(
        p,
        &[
            ("sessionId", id),
            ("silentMs", p.get(c"silent")?),
            ("phase", p.get(c"phase")?),
            ("reason", v.get(c"reason")?),
            ("confirmations", count),
        ],
    )?;
    if !p.get(c"autoCancel")?.truthy()? {
        details.set(c"action", text(p, "observe_only")?)?;
        w::warn(p, "stalled_turn_observed", details)?;
        let out = w::row(p, "observed", v.get(c"reason")?)?;
        out.set(c"autoCancel", flag(p, false)?)?;
        return Ok(out);
    }
    let state = copy(p, &[("details", details), ("verdict", v)])?;
    then(
        call(
            p.get(c"deps")?,
            c"cancelTurn",
            &[
                id,
                fields(
                    p,
                    &[
                        (
                            "reason",
                            cat(p, &[text(p, "stalled_")?, v.get(c"reason")?])?,
                        ),
                        ("killReason", text(p, "stalled_recovery")?),
                        ("source", text(p, "stalled_recovery")?),
                    ],
                )?,
            ],
        )?,
        state,
        |p, a| {
            let details = p.get(c"details")?;
            details.set(c"result", w::result_code(a[0])?)?;
            w::warn(p, "stalled_turn_recovered", details)?;
            let out = w::row(p, "cancelled", p.get(c"verdict")?.get(c"reason")?)?;
            out.set(c"result", a[0])?;
            Ok(out)
        },
    )
}

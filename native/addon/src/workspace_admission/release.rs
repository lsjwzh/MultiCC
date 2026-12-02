use super::*;
pub(super) fn finalized<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let context = a[0];
    let resolved = a[1];
    let id = context.get(c"sessionName")?;
    let v = active(p, id)?;
    if !v.optional(c"evidenceBound")?.truthy()?
        || !v
            .get(c"turnId")?
            .equals(context.get(c"turn")?.optional(c"turnId")?)?
        || v.get(c"evidencePending")?.truthy()?
    {
        return undef(p);
    }
    let mut succeeded = false;
    if !context.get(c"terminalBlocked")?.truthy()? {
        let effects = resolved.get(c"effects")?;
        for i in 0..length(effects)? {
            let e = effects.element(i)?;
            if e.get(c"type")?.is_string("classify-turn-end")?
                && e.get(c"classification")?.is_string("succeeded")?
            {
                succeeded = true;
                break;
            }
        }
    }
    let pending = optional(p, c"pendingInput", &[id])?;
    v.set(c"employeeWaitingUser", flag(p, pending.truthy()?)?)?;
    let facts = resolved.get(c"facts")?;
    call(
        v.get(c"releaseEvidence")?,
        c"finalized",
        &[fields(
            p,
            &[
                (
                    "attemptId",
                    context
                        .get(c"runner")?
                        .get(c"providerAttempt")?
                        .optional(c"routeAttemptId")?,
                ),
                ("succeeded", flag(p, succeeded)?),
                ("pendingInput", flag(p, pending.truthy()?)?),
                (
                    "cancelled",
                    flag(
                        p,
                        in_strings(
                            facts.get(c"killReason")?,
                            &["user_cancel", "new_user_message"],
                        )? || facts
                            .get(c"completion")?
                            .optional(c"state")?
                            .is_string("cancelled")?,
                    )?,
                ),
                (
                    "failed",
                    flag(
                        p,
                        facts
                            .get(c"completion")?
                            .optional(c"state")?
                            .is_string("failed")?
                            || facts.get(c"apiError")?.truthy()?
                            || facts.get(c"adapterError")?.truthy()?,
                    )?,
                ),
                (
                    "resultDurable",
                    flag(p, context.get(c"turn")?.get(c"resultDurable")?.is_true()?)?,
                ),
                (
                    "usageDurable",
                    flag(p, context.get(c"usageDurable")?.is_true()?)?,
                ),
            ],
        )?],
    )?;
    drain(p, id, v)?;
    undef(p)
}
pub(super) fn settled<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let id = a[0];
    let v = active(p, id)?;
    if !v.truthy()? {
        return undef(p);
    }
    v.set(
        c"terminal",
        or(a[1], fields(p, &[("status", text(p, "stopped")?)])?)?,
    )?;
    if v.get(c"terminalAt")?.nullish()? {
        v.set(c"terminalAt", date_now(p)?)?;
    }
    let c = fields(p, &[("p", p), ("id", id), ("permit", v)])?;
    p.global()?
        .get(c"queueMicrotask")?
        .call_plain(&[function(c, "terminal", 0, 0, |c, _| {
            async_result(c, || {
                let p = c.get(c"p")?;
                let d = deps(p)?;
                let work = async_result(c, || {
                    let f = or(d.get(c"pendingInputAsync")?, d.get(c"pendingInput")?)?;
                    if f.nullish()? {
                        undef(c)
                    } else {
                        f.call_plain(&[c.get(c"id")?])
                    }
                })?;
                let work = recover(work, c, |c, a| {
                    event(
                        c.get(c"p")?,
                        "workspace_pending_input_unavailable",
                        &[("sessionId", c.get(c"id")?), ("code", a[0].get(c"code")?)],
                    )?;
                    flag(c, true)
                })?;
                then(work, c, |c, a| {
                    let p = c.get(c"p")?;
                    let v = c.get(c"permit")?;
                    v.set(c"employeeWaitingUser", flag(p, a[0].truthy()?)?)?;
                    call(
                        v.get(c"releaseEvidence")?,
                        c"terminal",
                        &[
                            or(v.get(c"terminal")?.get(c"status")?, text(c, "stopped")?)?,
                            v.get(c"attemptId")?,
                            flag(c, a[0].truthy()?)?,
                        ],
                    )?;
                    drain(p, c.get(c"id")?, v)?;
                    undef(c)
                })
            })
        })?])?;
    undef(p)
}
fn invalid(c: L<'_>, bump: bool) -> Result<bool> {
    let p = c.get(c"p")?;
    let v = c.get(c"permit")?;
    Ok(closed(p)?
        || !active(p, c.get(c"id")?)?.equals(v)?
        || (bump && v.get(c"fenceNeedsBump")?.truthy()?)
        || live(p, c.get(c"id")?)?)
}
pub(super) fn drain<'a>(p: L<'a>, id: L<'a>, v: L<'a>) -> Result<L<'a>> {
    async_result(p, || {
        if v.get(c"draining")?.truthy()? {
            return or(v.get(c"drainPromise")?, null(p)?);
        }
        if closed(p)?
            || !active(p, id)?.equals(v)?
            || !v.get(c"terminal")?.truthy()?
            || v.get(c"evidencePending")?.truthy()?
            || live(p, id)?
        {
            return null(p);
        }
        v.set(c"draining", flag(p, true)?)?;
        let pending_release = v.optional(c"employeeReleaseContext")?;
        let c = if pending_release.truthy()? {
            pending_release
        } else {
            fields(
                p,
                &[
                    ("p", p),
                    ("id", id),
                    ("permit", v),
                    ("startedAt", date_now(p)?),
                    ("observation", null(p)?),
                    ("code", null(p)?),
                    ("error", null(p)?),
                ],
            )?
        };
        let work = async_result(c, || {
            if pending_release.truthy()? {
                return finish_release(c);
            }
            let w = rc(p, c"workspace", &[v.get(c"lease")?.get(c"workspaceId")?])?;
            c.set(c"workspace", w)?;
            let residency = optional(p, c"parkPersistent", &[id, w])?;
            if residency.truthy()? && !residency.get(c"parked")?.is_true()? {
                return undef(c);
            }
            let parked = residency.optional(c"parked")?.is_true()?;
            c.set(c"parked", flag(c, parked)?)?;
            if parked {
                after_stop(c, &mut [null(c)?])
            } else {
                then(optional(p, c"closePersistent", &[id])?, c, after_stop)
            }
        })?;
        let work = recover(work, c, |c, a| {
            event(
                c.get(c"p")?,
                "workspace_release_retained",
                &[("sessionId", c.get(c"id")?), ("code", a[0].get(c"code")?)],
            )?;
            undef(c)
        })?;
        let release = finally(work, c, |c, _| {
            c.get(c"permit")?.set(c"draining", flag(c, false)?)?;
            undef(c)
        })?;
        v.set(c"drainPromise", release)?;
        c.set(c"release", release)?;
        finally(release, c, |c, _| {
            let v = c.get(c"permit")?;
            if v.get(c"drainPromise")?.equals(c.get(c"release")?)? {
                v.set(c"drainPromise", null(c)?)?;
            }
            undef(c)
        })
    })
}
fn after_stop<'a>(c: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let p = c.get(c"p")?;
    let v = c.get(c"permit")?;
    let id = c.get(c"id")?;
    if closed(p)?
        || (!c.get(c"parked")?.truthy()? && !a[0].optional(c"closed")?.is_true()?)
        || !active(p, id)?.equals(v)?
        || live(p, id)?
    {
        return undef(c);
    }
    c.set(c"stoppedAt", date_now(c)?)?;
    let pending = v.get(c"pendingWriterReleases")?;
    if pending.truthy()? {
        list(call(pending, c"values", &[])?)?.for_each(|writer| {
            sc(p, c"writerLeaseRelease", &[writer])?;
            delete(pending, writer.get(c"writerId")?)?;
            Ok(())
        })?;
    }
    if v.get(c"fenceNeedsBump")?.truthy()? {
        delivery::activity(p, id, v.get(c"fenceNeedsBump")?)?;
    }
    c.set(
        c"writerFenceVersion",
        sc(p, c"writerFenceSnapshot", &[delivery::fence(v)?])?,
    )?;
    let has_evidence = v.get(c"evidenceBound")?.truthy()?
        && (call(v.get(c"releaseEvidence")?, c"result", &[])?.truthy()?
            || ec(p, c"deliveryFinalized", &[v.get(c"turnId")?])?.truthy()?);
    c.set(c"hasEvidence", flag(c, has_evidence)?)?;
    if !has_evidence {
        return commit(c);
    }
    let work = async_result(c, || {
        p.get(c"capture")?
            .call_plain(&[c.get(c"workspace")?.get(c"path")?])
    })?;
    let work = then(work, c, |c, a| {
        c.set(c"code", a[0])?;
        undef(c)
    })?;
    let work = recover(work, c, |c, a| {
        let msg = a[0].get(c"message")?;
        c.set(
            c"error",
            if matches(msg, "^code_[a-z_]+$")? {
                msg
            } else {
                text(c, "code_observation_failed")?
            },
        )?;
        undef(c)
    })?;
    then(work, c, |c, _| {
        let p = c.get(c"p")?;
        c.set(
            c"observation",
            call(
                root(p)?.get(c"repoActor")?,
                c"status",
                &[c.get(c"code")?.optional(c"operationId")?],
            )?,
        )?;
        if invalid(c, true)? {
            return undef(c);
        }
        commit(c)
    })
}
fn commit(c: L<'_>) -> Result<L<'_>> {
    let p = c.get(c"p")?;
    let v = c.get(c"permit")?;
    let id = c.get(c"id")?;
    // The existing Rust store transaction owns evidence, generation/fence validation
    // and release together. Host workload is rechecked inside this transaction.
    let committed = sc(
        p,
        c"transaction",
        &[function(c, "releaseTransaction", 0, 0, |c, _| {
            let p = c.get(c"p")?;
            let v = c.get(c"permit")?;
            let result = if c.get(c"hasEvidence")?.truthy()? {
                sc(
                    p,
                    c"finalizeStoppedDelivery",
                    &[copy(
                        delivery::fence(v)?,
                        &[
                            ("turnId", v.get(c"turnId")?),
                            ("writerFenceVersion", c.get(c"writerFenceVersion")?),
                            ("result", call(v.get(c"releaseEvidence")?, c"result", &[])?),
                            ("code", c.get(c"code")?),
                            ("error", c.get(c"error")?),
                            ("now", date_now(c)?),
                        ],
                    )?],
                )?
            } else {
                null(c)?
            };
            if invalid(c, true)? {
                return Err(fail(c, "writer_reactivated")?);
            }
            sc(
                p,
                c"writerFenceRelease",
                &[copy(
                    delivery::fence(v)?,
                    &[
                        ("writerFenceVersion", c.get(c"writerFenceVersion")?),
                        (
                            "reason",
                            or(v.get(c"terminal")?.get(c"status")?, text(c, "stopped")?)?,
                        ),
                        ("now", date_now(c)?),
                    ],
                )?],
            )?;
            Ok(result)
        })?],
    )?;
    if committed.optional(c"barrierError")?.truthy()? {
        event(
            p,
            "writer_barrier_not_recorded",
            &[("sessionId", id), ("code", committed.get(c"barrierError")?)],
        )?;
    }
    let code = c.get(c"code")?;
    let w = c.get(c"workspace")?;
    if code.optional(c"revision")?.truthy()? {
        put(
            p.get(c"lastReleasedCode")?,
            w.get(c"id")?,
            fields(
                c,
                &[
                    ("revision", code.get(c"revision")?),
                    ("head", coalesce(code.get(c"head")?, null(c)?)?),
                    ("dirty", coalesce(code.get(c"dirty")?, null(c)?)?),
                ],
            )?,
        )?;
    } else {
        delete(p.get(c"lastReleasedCode")?, w.get(c"id")?)?;
    }
    // Keep the committed context for retry if the independent employee DB is
    // unavailable. A later permit cannot be released by this owner's token.
    v.set(c"employeeReleaseContext", c)?;
    finish_release(c)
}
fn finish_release(c: L<'_>) -> Result<L<'_>> {
    let p = c.get(c"p")?;
    let v = c.get(c"permit")?;
    let work = employee_locks::release(p, v, v.optional(c"employeeWaitingUser")?.truthy()?)?;
    if work.nullish()? {
        finish_released(c, &mut [])
    } else {
        then(work, c, finish_released)
    }
}
fn finish_released<'a>(c: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let p = c.get(c"p")?;
    let v = c.get(c"permit")?;
    let id = c.get(c"id")?;
    v.set(c"employeeReleaseContext", null(c)?)?;
    if active(p, id)?.equals(v)? {
        delete(p.get(c"active")?, id)?;
    }
    let start = c.get(c"startedAt")?.number()?;
    let stopped = c.get(c"stoppedAt")?.number()?;
    let terminal = v.get(c"terminalAt")?.number()?;
    let observation = c.get(c"observation")?;
    event(
        p,
        "workspace_release_completed",
        &[
            ("sessionId", id),
            ("turnId", v.get(c"turnId")?),
            ("terminalWaitMs", num(c, start - terminal)?),
            ("stopMs", num(c, stopped - start)?),
            ("evidenceMs", num(c, date_now(c)?.number()? - stopped)?),
            ("totalMs", num(c, date_now(c)?.number()? - terminal)?),
            (
                "observationQueueMs",
                if observation.truthy()? {
                    num(
                        c,
                        observation.get(c"startedAt")?.number()?
                            - observation.get(c"createdAt")?.number()?,
                    )?
                } else {
                    null(c)?
                },
            ),
            (
                "observationMs",
                if observation.truthy()? {
                    num(
                        c,
                        observation.get(c"finishedAt")?.number()?
                            - observation.get(c"startedAt")?.number()?,
                    )?
                } else {
                    null(c)?
                },
            ),
        ],
    )?;
    undef(c)
}

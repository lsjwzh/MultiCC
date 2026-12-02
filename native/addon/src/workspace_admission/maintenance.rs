use super::*;
fn limit(p: L<'_>, key: &CStr, fallback: f64) -> Result<f64> {
    let n = deps(p)?.get(c"budgets")?.optional(key)?.explicit_number()?;
    Ok(if n.is_finite() && n >= 0. {
        n
    } else {
        fallback
    })
}
pub(super) fn reclaim(p: L<'_>, force: bool) -> Result<L<'_>> {
    if closed(p)? {
        return array(p);
    }
    let at = date_now(p)?;
    if !force
        && at.number()? - p.get(c"lastResidencyReclaimAt")?.number()?
            < limit(p, c"residencyReclaimMs", 60000.)?
    {
        return array(p);
    }
    p.set(c"lastResidencyReclaimAt", at)?;
    let reclaimed = match rc(
        p,
        c"reclaim",
        &[function(p, "observeResidency", 1, 1, |p, a| {
            text(
                p,
                if exists(p, a[0].get(c"path")?)? {
                    "present"
                } else {
                    "gone"
                },
            )
        })?],
    ) {
        Ok(v) => v,
        Err(e) => {
            let e = caught_value(p, e)?;
            event(
                p,
                "workspace_residency_reclaim_failed",
                &[("code", e.get(c"code")?)],
            )?;
            return array(p);
        }
    };
    reclaimed.for_each(|id| event(p, "workspace_residency_reclaimed", &[("workspaceId", id)]))?;
    Ok(reclaimed)
}
fn pid_alive(pid: L<'_>) -> Result<Option<bool>> {
    if !integer(pid)? || pid.number()? <= 0. {
        return Ok(None);
    }
    match call(
        pid.global()?.get(c"process")?,
        c"kill",
        &[pid, num(pid, 0.)?],
    ) {
        Ok(_) => Ok(Some(true)),
        Err(e) => Ok(Some(
            caught_value(pid, e)?
                .optional(c"code")?
                .is_string("EPERM")?,
        )),
    }
}
fn age<'a>(l: L<'a>, at: L<'a>) -> Result<f64> {
    Ok(at.number()?
        - or(
            l.get(c"updatedAt")?,
            or(l.get(c"acquiredAt")?, num(l, 0.)?)?,
        )?
        .explicit_number()?)
}
fn reap_writers<'a>(p: L<'a>, l: L<'a>, at: L<'a>) -> Result<()> {
    let record = match sc(p, c"writerLeaseList", &[l.get(c"workspaceId")?]) {
        Ok(v) => v,
        Err(e) => {
            let e = caught_value(p, e)?;
            event(
                p,
                "workspace_writer_lease_list_failed",
                &[
                    ("workspaceId", l.get(c"workspaceId")?),
                    ("code", e.get(c"code")?),
                ],
            )?;
            return Ok(());
        }
    };
    if !record.truthy()? || !record.get(c"leaseId")?.equals(l.get(c"id")?)? {
        return Ok(());
    }
    let writers = record.get(c"writers")?;
    let writers = if writers.truthy()? && object(writers)? {
        writers
    } else {
        obj(p)?
    };
    let age = age(l, at)?;
    entries(writers)?.for_each(|pair| {
        let id = pair.element(0)?;
        let w = pair.element(1)?;
        if !w.optional(c"state")?.is_string("active")? {
            return Ok(());
        }
        let dead = pid_alive(w.get(c"pid")?)? == Some(false)
            && !call(
                call(root(p)?, c"getWriterGroup", &[])?,
                c"groupAlive",
                &[w.get(c"pid")?],
            )?
            .truthy()?;
        if !dead && age < limit(p, c"staleUncertainMs", 300000.)? {
            return Ok(());
        }
        let input = fields(
            p,
            &[
                ("leaseId", l.get(c"id")?),
                ("epoch", l.get(c"epoch")?),
                ("generation", l.get(c"generation")?),
                ("sessionId", l.get(c"sessionId")?),
                ("workspaceId", l.get(c"workspaceId")?),
                ("writerId", id),
                ("writerKind", w.get(c"kind")?),
            ],
        )?;
        let result = (|| {
            sc(p, c"writerLeaseRelease", &[input])?;
            event(
                p,
                "workspace_writer_lease_reaped",
                &[
                    ("workspaceId", l.get(c"workspaceId")?),
                    ("writerId", id),
                    ("kind", w.get(c"kind")?),
                    ("pid", coalesce(w.get(c"pid")?, null(p)?)?),
                    ("ageMs", num(p, age)?),
                ],
            )
        })();
        if let Err(e) = result {
            let e = caught_value(p, e)?;
            event(
                p,
                "workspace_writer_lease_reap_failed",
                &[
                    ("workspaceId", l.get(c"workspaceId")?),
                    ("writerId", id),
                    ("code", e.get(c"code")?),
                ],
            )?;
        }
        Ok(())
    })
}
pub(super) fn reap(p: L<'_>) -> Result<()> {
    if closed(p)? {
        return Ok(());
    }
    let at = date_now(p)?;
    rc(p, c"snapshot", &[])?.get(c"leases")?.for_each(|l| {
        reap_writers(p, l, at)?;
        let is_uncertain = l.get(c"state")?.is_string("uncertain")?;
        let is_reserved = l.get(c"state")?.is_string("reserved")?;
        if !is_uncertain && !is_reserved {
            return Ok(());
        }
        let w = rc(p, c"workspace", &[l.get(c"workspaceId")?])?;
        if !w.truthy()? || siblings(p, w.get(c"ownerId")?, None, true)? {
            return Ok(());
        }
        let age = age(l, at)?;
        let mut clear_active = false;
        let (reason, reclaimed_event, failed_event) = if is_uncertain {
            if pid_alive(l.get(c"pid")?)? != Some(false)
                && age < limit(p, c"staleUncertainMs", 300000.)?
            {
                return Ok(());
            }
            (
                "reclaimed_stale_uncertain",
                "workspace_uncertain_lease_reclaimed",
                "workspace_uncertain_lease_reclaim_failed",
            )
        } else {
            let sid = l.get(c"sessionId")?;
            let current_permit = active(p, sid)?;
            let has_matching_permit = current_permit.truthy()?
                && current_permit
                    .optional(c"lease")?
                    .optional(c"id")?
                    .equals(l.get(c"id")?)?;
            let orphan_ready =
                !has_matching_permit && age >= limit(p, c"staleReservedOrphanMs", 5000.)?;
            let stale_ready = age >= limit(p, c"staleUncertainMs", 300000.)?;
            if !orphan_ready && !stale_ready {
                return Ok(());
            }
            clear_active = has_matching_permit;
            (
                "reclaimed_stale_reserved",
                "workspace_reserved_lease_reclaimed",
                "workspace_reserved_lease_reclaim_failed",
            )
        };
        let result = (|| {
            release_lease(p, l, true, text(p, reason)?)?;
            if clear_active {
                let _ = delete(p.get(c"active")?, l.get(c"sessionId")?);
            }
            event(
                p,
                reclaimed_event,
                &[
                    ("workspaceId", l.get(c"workspaceId")?),
                    ("sessionId", l.get(c"sessionId")?),
                    ("ageMs", num(p, age)?),
                ],
            )
        })();
        if let Err(e) = result {
            let e = caught_value(p, e)?;
            event(
                p,
                failed_event,
                &[
                    ("workspaceId", l.get(c"workspaceId")?),
                    ("code", e.get(c"code")?),
                ],
            )?;
        }
        Ok(())
    })
}
pub(super) fn stuck<'a>(p: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let since = get(p.get(c"blockedSince")?, id)?;
    if !since.truthy()?
        || date_now(p)?.number()? - since.number()? < limit(p, c"stuckBlockedMs", 1800000.)?
    {
        return null(p);
    }
    let v = active(p, id)?;
    if (v.truthy()? && !v.get(c"terminal")?.truthy()?) || !live(p, id)? {
        disarm(p, id)?;
        return null(p);
    }
    if !callable(deps(p)?.get(c"backgroundSilence")?)? {
        return null(p);
    }
    let silence = match dc(p, c"backgroundSilence", &[id]).and_then(|v| v.explicit_number()) {
        Ok(n) => n,
        Err(e) => {
            caught_value(p, e)?;
            f64::INFINITY
        }
    };
    let quiet =
        silence == 0. || silence.is_nan() || silence >= limit(p, c"stuckSilenceMs", 600000.)?;
    if quiet {
        fields(p, &[("since", since), ("silence", num(p, silence)?)])
    } else {
        null(p)
    }
}
pub(super) fn notice(p: L<'_>) -> Result<()> {
    if closed(p)? {
        return Ok(());
    }
    list(call(p.get(c"blockedSince")?, c"keys", &[])?)?.for_each(|id| {
        let stuck = stuck(p, id)?;
        if !stuck.truthy()? || has(p.get(c"stuckNoticed")?, id)? {
            return Ok(());
        }
        call(p.get(c"stuckNoticed")?, c"add", &[id])?;
        let lease_id = match (|| {
            let w = identify(p, id)?;
            or(lease(p, w.optional(c"id")?)?.optional(c"id")?, null(p)?)
        })() {
            Ok(v) => v,
            Err(e) => {
                caught_value(p, e)?;
                null(p)?
            }
        };
        event(
            p,
            "workspace_delivery_stuck",
            &[
                ("sessionId", id),
                ("leaseId", lease_id),
                (
                    "blockedMs",
                    num(p, date_now(p)?.number()? - stuck.get(c"since")?.number()?)?,
                ),
                (
                    "silenceMs",
                    if finite(stuck.get(c"silence")?)? {
                        stuck.get(c"silence")?
                    } else {
                        null(p)?
                    },
                ),
                ("hint", text(p, "stop_the_writer_manually")?),
            ],
        )
    })
}
fn refused<'a>(p: L<'a>, code: L<'a>) -> Result<L<'a>> {
    fields(
        p,
        &[
            ("ok", flag(p, false)?),
            ("escalated", flag(p, false)?),
            ("released", flag(p, false)?),
            ("code", code),
        ],
    )
}
pub(super) fn escalate<'a>(p: L<'a>, id: L<'a>, opts: L<'a>) -> Result<L<'a>> {
    if closed(p)? {
        return refused(p, text(p, "admission_closed")?);
    }
    if has(p.get(c"escalating")?, id)? {
        return refused(p, text(p, "escalation_in_progress")?);
    }
    if !opts.get(c"trusted")?.truthy()? && !has(p.get(c"blockedSince")?, id)? {
        return refused(p, text(p, "no_blocked_delivery")?);
    }
    let w = match identify(p, id) {
        Ok(v) => v,
        Err(e) => {
            let e = caught_value(p, e)?;
            return refused(
                p,
                or(e.get(c"code")?, text(p, "workspace_identity_unresolved")?)?,
            );
        }
    };
    let l = if w.truthy()? {
        lease(p, w.get(c"id")?)?
    } else {
        w
    };
    if !l.truthy()? || !active_state(l.get(c"state")?)? {
        return refused(p, text(p, "no_active_lease")?);
    }
    if !l.get(c"sessionId")?.equals(id)? {
        return refused(p, text(p, "workspace_owned_by_other_session")?);
    }
    let v = active(p, id)?;
    if v.truthy()? && !v.get(c"terminal")?.truthy()? {
        return refused(p, text(p, "turn_still_running")?);
    }
    call(p.get(c"escalating")?, c"add", &[id])?;
    let c = fields(
        p,
        &[
            ("p", p),
            ("id", id),
            ("workspace", w),
            ("lease", l),
            ("permit", v),
            (
                "reason",
                with_default(opts.get(c"reason")?, text(p, "force_release")?)?,
            ),
            (
                "source",
                with_default(opts.get(c"source")?, text(p, "host")?)?,
            ),
        ],
    )?;
    let work = async_result(c, || {
        let work = then(
            call(
                p.get(c"writers")?,
                c"stopDescendants",
                &[l.get(c"pid")?, pick(c, &[c"reason"])?],
            )?,
            c,
            |c, a| {
                let p = c.get(c"p")?;
                c.set(c"descendants", a[0])?;
                let reaped = match optional(
                    p,
                    c"reapBackground",
                    &[
                        c.get(c"id")?,
                        fields(
                            c,
                            &[(
                                "reason",
                                cat(c, &[text(c, "escalated:")?, string(c.get(c"reason")?)?])?,
                            )],
                        )?,
                    ],
                ) {
                    Ok(v) => or(v, num(c, 0.)?)?,
                    Err(e) => {
                        let e = caught_value(c, e)?;
                        event(
                            p,
                            "workspace_escalation_reap_failed",
                            &[
                                ("sessionId", c.get(c"id")?),
                                ("code", or(e.get(c"code")?, text(c, "reap_failed")?)?),
                            ],
                        )?;
                        num(c, 0.)?
                    }
                };
                c.set(c"reaped", reaped)?;
                let work = async_result(c, || optional(p, c"closePersistent", &[c.get(c"id")?]))?;
                let work = then(work, c, |c, a| {
                    flag(c, a[0].optional(c"closed")?.is_true()?)
                })?;
                recover(work, c, |c, a| {
                    event(
                        c.get(c"p")?,
                        "workspace_escalation_close_failed",
                        &[
                            ("sessionId", c.get(c"id")?),
                            ("code", or(a[0].get(c"code")?, text(c, "close_failed")?)?),
                        ],
                    )?;
                    flag(c, false)
                })
            },
        )?;
        let work = then(work, c, |c, a| {
            let p = c.get(c"p")?;
            let desc = c.get(c"descendants")?;
            c.set(c"closedOk", a[0])?;
            c.set(c"killed", desc.get(c"killed")?)?;
            c.set(c"survivors", list(desc.get(c"survivors")?)?)?;
            if !a[0].truthy()? && c.get(c"lease")?.get(c"pid")?.truthy()? {
                then(
                    call(
                        p.get(c"writers")?,
                        c"stopWriter",
                        &[c.get(c"lease")?.get(c"pid")?, pick(c, &[c"reason"])?],
                    )?,
                    c,
                    |c, a| {
                        c.set(c"closedOk", a[0].get(c"ok")?)?;
                        // Inputs are stop receipts from the writer port (numeric killed counts).
                        c.set(
                            c"killed",
                            num(
                                c,
                                c.get(c"killed")?.number()? + a[0].get(c"killed")?.number()?,
                            )?,
                        )?;
                        let combined = call(
                            c.get(c"survivors")?,
                            c"concat",
                            &[list(a[0].get(c"survivors")?)?],
                        )?;
                        c.set(
                            c"survivors",
                            list(c.global()?.get(c"Set")?.construct(&[combined])?)?,
                        )?;
                        undef(c)
                    },
                )
            } else {
                undef(c)
            }
        })?;
        then(work, c, |c, _| {
            c.set(c"deadline", num(c, date_now(c)?.number()? + 2000.)?)?;
            wait_settle(c)
        })
    })?;
    finally(work, c, |c, _| {
        delete(c.get(c"p")?.get(c"escalating")?, c.get(c"id")?)?;
        undef(c)
    })
}
fn wait_settle(c: L<'_>) -> Result<L<'_>> {
    let p = c.get(c"p")?;
    let id = c.get(c"id")?;
    if live(p, id)? && date_now(c)?.number()? < c.get(c"deadline")?.number()? {
        return then(promise_after(c, num(c, 100.)?)?, c, |c, _| wait_settle(c));
    }
    let still_live = live(p, id)?;
    let l = c.get(c"lease")?;
    let outcome = fields(
        c,
        &[
            ("reason", c.get(c"reason")?),
            ("source", c.get(c"source")?),
            ("killed", c.get(c"killed")?),
            ("reaped", c.get(c"reaped")?),
            ("closed", c.get(c"closedOk")?),
            ("live", flag(c, still_live)?),
            ("stop", c.get(c"descendants")?.get(c"code")?),
            ("survivors", c.get(c"survivors")?),
        ],
    )?;
    c.set(c"outcome", outcome)?;
    if length(c.get(c"survivors")?)? > 0 || !c.get(c"closedOk")?.truthy()? || still_live {
        dc(
            p,
            c"log",
            &[
                text(c, "workspace_escalation_incomplete")?,
                copy(outcome, &[("sessionId", id), ("leaseId", l.get(c"id")?)])?,
            ],
        )?;
        return copy(
            outcome,
            &[
                ("ok", flag(c, false)?),
                ("escalated", flag(c, true)?),
                ("released", flag(c, false)?),
            ],
        );
    }
    disarm(p, id)?;
    if c.get(c"permit")?.truthy()? {
        then(release::drain(p, id, c.get(c"permit")?)?, c, after_release)
    } else {
        release_lease(
            p,
            l,
            true,
            cat(c, &[text(c, "escalated:")?, string(c.get(c"reason")?)?])?,
        )?;
        after_release(c, &mut [])
    }
}
fn after_release<'a>(c: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let p = c.get(c"p")?;
    let released = !active_state(lease(p, c.get(c"workspace")?.get(c"id")?)?.optional(c"state")?)?;
    dc(
        p,
        c"log",
        &[
            text(
                c,
                if released {
                    "workspace_lease_escalated"
                } else {
                    "workspace_escalation_release_pending"
                },
            )?,
            copy(
                c.get(c"outcome")?,
                &[
                    ("sessionId", c.get(c"id")?),
                    ("leaseId", c.get(c"lease")?.get(c"id")?),
                ],
            )?,
        ],
    )?;
    copy(
        c.get(c"outcome")?,
        &[
            ("ok", flag(c, released)?),
            ("escalated", flag(c, true)?),
            ("released", flag(c, released)?),
        ],
    )
}

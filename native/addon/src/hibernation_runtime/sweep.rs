use super::*;

fn candidates(p: L<'_>) -> Result<L<'_>> {
    let groups = map(p)?;
    let out = array(p)?;
    let limit = p.get(c"awakeLimit")?.number()?;
    call(p.get(c"records")?, c"values", &[])?.for_each(|r| {
        if !r.optional(c"kind")?.is_string("chat")?
            || !yes(r, c"taskBoundTaskId")?
            || yes(r, c"workspaceOwnerSessionId")?
            || yes(r, c"ephemeral")?
            || yes(r, c"experimental")?
            || yes(r, c"experimentalMode")?
            || state(r)? != "awake"
            || !p.get(c"pathExists")?.call_plain(&[r])?.truthy()?
            || triggers(r)?
            || running_task(r)?
            || git_busy(r)?
        {
            return Ok(());
        }
        let key = r.get(c"dirId")?;
        let rows = get(groups, key)?;
        let rows = if rows.undefined()? {
            let rows = array(p)?;
            put(groups, key, rows)?;
            rows
        } else {
            rows
        };
        push(rows, r)
    })?;
    let compare = function(p, "leastRecent", 2, 2, |p, a| {
        fn time(r: L<'_>) -> Result<f64> {
            if let Some(at) = millis(r.get(c"lastWorkAt")?)? {
                return Ok(at);
            }
            Ok(millis(r.get(c"createdAt")?)?.unwrap_or(0.))
        }
        let d = time(a[0])? - time(a[1])?;
        if d != 0. {
            num(p, d)
        } else {
            call(a[0].get(c"id")?, c"localeCompare", &[a[1].get(c"id")?])
        }
    })?;
    call(groups, c"values", &[])?.for_each(|rows| {
        let len = length(rows)? as f64;
        if len > limit {
            call(rows, c"sort", &[compare])?;
            slice(rows, 0., Some(len - limit))?.for_each(|r| push(out, r))?
        }
        Ok(())
    })?;
    Ok(out)
}
pub(super) fn budget(p: L<'_>) -> Result<L<'_>> {
    async_result(p, || {
        let rows = if yes(p, c"awakeLimit")? {
            candidates(p)?
        } else {
            array(p)?
        };
        let c = fields(
            p,
            &[
                ("p", p),
                ("rows", rows),
                ("index", num(p, 0.)?),
                ("hibernated", num(p, 0.)?),
            ],
        )?;
        next(c)
    })
}
fn next(c: L<'_>) -> Result<L<'_>> {
    let p = c.get(c"p")?;
    let rows = c.get(c"rows")?;
    let idx = c.get(c"index")?.number()? as u32;
    let count = length(rows)?;
    if idx >= count {
        if count > 0 {
            publish(p, "budget", "success", null(c)?, null(c)?)?
        }
        return fields(
            c,
            &[
                ("considered", num(c, count as f64)?),
                ("hibernated", c.get(c"hibernated")?),
            ],
        );
    }
    let id = rows.element(idx)?.get(c"id")?;
    c.set(c"index", num(c, idx as f64 + 1.)?)?;
    let opt = fields(
        c,
        &[
            ("eligibilityChecked", flag(c, true)?),
            ("ignoreIdle", flag(c, true)?),
            ("allowTypes", strings(c, &["worker"])?),
        ],
    )?;
    let q = async_result(c, || {
        serialized(ctx(p, id, opt)?, id, transitions::hibernate)
    })?;
    then(recover(q, c, |c, _| null(c))?, c, |c, a| {
        if yes(a[0], c"ok")? && yes(a[0], c"hibernated")? {
            c.set(c"hibernated", num(c, c.get(c"hibernated")?.number()? + 1.)?)?
        }
        next(c)
    })
}
pub(super) fn sweep(p: L<'_>) -> Result<L<'_>> {
    let run = function(p, "sweep", 0, 0, |p, _| {
        async_result(p, || {
            let rec = p.get(c"reclaimer")?;
            let rows = call(rec, c"candidatesFor", &[])?;
            let c = fields(p, &[("p", p), ("rows", rows)])?;
            then(call(rec, c"runCandidates", &[rows])?, c, |c, a| {
                c.set(c"out", a[0])?;
                then(budget(c.get(c"p")?)?, c, |c, a| {
                    publish(c.get(c"p")?, "sweep", "success", null(c)?, null(c)?)?;
                    let out = result(c, true, &[("considered", c.get(c"rows")?.get(c"length")?)])?;
                    out.spread_from(c.get(c"out")?)?;
                    out.set(c"budget", a[0])?;
                    Ok(out)
                })
            })
        })
    })?;
    call(p.get(c"coord")?, c"once", &[run])
}
fn failed<'a>(p: L<'a>, err: L<'a>, considered: L<'a>, count: f64) -> Result<L<'a>> {
    result(
        p,
        false,
        &[
            ("code", err),
            ("considered", considered),
            ("attempted", num(p, 0.)?),
            ("hibernated", num(p, 0.)?),
            ("failed", num(p, count)?),
            ("skipped", num(p, 0.)?),
        ],
    )
}
pub(super) fn reclaim<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(p, || {
        let o = default_object(a[0])?;
        if yes(p, c"stopped")? {
            return failed(p, text(p, "hibernation_stopped")?, num(p, 0.)?, 0.);
        }
        let dir = with_default(o.get(c"dirId")?, null(p)?)?;
        let idle = with_default(o.get(c"idleMs")?, null(p)?)?;
        let force = with_default(o.get(c"force")?, flag(p, false)?)?;
        let rec = p.get(c"reclaimer")?;
        let rows = call(
            rec,
            c"candidatesFor",
            &[fields(
                p,
                &[
                    ("dirId", dir),
                    ("ignoreIdle", force),
                    ("idleMs", idle),
                    ("reportSkips", flag(p, true)?),
                ],
            )?],
        )?;
        let limit = o.get(c"limit")?.explicit_number()?;
        let limit = (if limit == 0. || limit.is_nan() {
            p.get(c"batchSize")?.number()?
        } else {
            limit
        })
        .clamp(1., 64.);
        let c = fields(
            p,
            &[
                ("dir", dir),
                ("idle", num(p, override_idle(p, o, force.truthy()?)?)?),
                ("rows", rows),
            ],
        )?;
        let work = async_result(c, || {
            call(
                rec,
                c"runCandidates",
                &[
                    rows,
                    fields(
                        p,
                        &[
                            ("limit", num(p, limit)?),
                            ("ignoreIdle", force),
                            ("idleMs", idle),
                        ],
                    )?,
                ],
            )
        })?;
        recover(
            then(work, c, |c, a| {
                let out = result(
                    c,
                    true,
                    &[
                        ("dirId", c.get(c"dir")?),
                        ("idleMs", c.get(c"idle")?),
                        ("considered", c.get(c"rows")?.get(c"length")?),
                    ],
                )?;
                out.spread_from(a[0])?;
                Ok(out)
            })?,
            c,
            |c, a| {
                failed(
                    c,
                    safe_code(c, a[0], "reclaim_failed")?,
                    c.get(c"rows")?.get(c"length")?,
                    1.,
                )
            },
        )
    })
}
fn enabled(p: L<'_>) -> Result<bool> {
    Ok(
        !yes(p, c"stopped")?
            && p.get(c"idleMs")?.positive()?
            && p.get(c"intervalMs")?.positive()?,
    )
}
fn schedule(p: L<'_>, delay: L<'_>) -> Result<()> {
    if !enabled(p)? {
        return Ok(());
    }
    let run = function(p, "scheduledSweep", 0, 0, |p, _| {
        async_result(p, || {
            let work = recover(async_result(p, || sweep(p))?, p, |p, a| {
                let logger = p.get(c"logger")?;
                let w = logger.get(c"warn")?;
                if !w.nullish()? {
                    w.call(
                        logger,
                        &[
                            text(p, "session_hibernation_sweep_failed")?,
                            fields(p, &[("code", safe_code(p, a[0], "sweep_failed")?)])?,
                        ],
                    )?;
                }
                undef(p)
            })?;
            then(work, p, |p, _| {
                p.set(c"timer", null(p)?)?;
                schedule(p, p.get(c"intervalMs")?)?;
                undef(p)
            })
        })
    })?;
    let timer = p.get(c"setTimeoutFn")?.call_plain(&[run, delay])?;
    p.set(c"timer", timer)?;
    let f = timer.optional(c"unref")?;
    if !f.nullish()? {
        f.call(timer, &[])?;
    }
    Ok(())
}
pub(super) fn start(p: L<'_>) -> Result<L<'_>> {
    if yes(p, c"timer")? || !enabled(p)? {
        return flag(p, false);
    }
    schedule(p, num(p, p.get(c"startupDelayMs")?.number()?.max(0.))?)?;
    flag(p, true)
}
pub(super) fn stop(p: L<'_>) -> Result<L<'_>> {
    async_result(p, || {
        p.set(c"stopped", flag(p, true)?)?;
        let timer = p.get(c"timer")?;
        if timer.truthy()? {
            p.get(c"clearTimeoutFn")?.call_plain(&[timer])?;
        }
        p.set(c"timer", null(p)?)?;
        let capacity = call(p.get(c"reclaimer")?, c"settleCapacity", &[])?;
        then(call(p.get(c"coord")?, c"join", &[capacity])?, p, |p, _| {
            undef(p)
        })
    })
}

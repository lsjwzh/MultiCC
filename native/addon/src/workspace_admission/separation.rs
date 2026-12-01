use super::*;
fn sibling_live(c: L<'_>) -> Result<bool> {
    siblings(c.get(c"p")?, c.get(c"source")?.get(c"id")?, None, true)
}
pub(super) fn run<'a>(p: L<'a>, input: L<'a>, work: L<'a>) -> Result<L<'a>> {
    // Match parameter destructuring: later host mutation cannot change the barrier identity.
    let input = fields(
        input,
        &[
            ("sessionId", input.get(c"sessionId")?),
            ("turnId", input.get(c"turnId")?),
            ("separationId", input.get(c"separationId")?),
        ],
    )?;
    let id = input.get(c"sessionId")?;
    if !id.truthy()?
        || !input.get(c"turnId")?.truthy()?
        || !input.get(c"separationId")?.truthy()?
        || !callable(work)?
    {
        return Err(fail(p, "separation_barrier_input_required")?);
    }
    let w = identify(p, id)?;
    let source = owner(p, id)?;
    let c = fields(
        p,
        &[
            ("p", p),
            ("id", id),
            ("input", input),
            ("workspace", w),
            ("source", source),
            ("work", work),
            ("stopped", flag(p, false)?),
        ],
    )?;
    let terminal = active(p, id)?;
    c.set(c"terminal", terminal)?;
    if terminal.optional(c"terminal")?.truthy()? && !live(p, id)? {
        if terminal.get(c"evidencePending")?.truthy()? {
            return then(
                then(terminal.get(c"evidencePending")?, c, drain_terminal)?,
                c,
                acquire,
            );
        }
        // Preserve immediate drain invocation when no evidence Promise is pending.
        if active(p, id)?.equals(terminal)? && !live(p, id)? {
            return then(release::drain(p, id, terminal)?, c, acquire);
        }
    }
    acquire(c, &mut [])
}
fn drain_terminal<'a>(c: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let p = c.get(c"p")?;
    let id = c.get(c"id")?;
    let terminal = c.get(c"terminal")?;
    if active(p, id)?.equals(terminal)? && !live(p, id)? {
        release::drain(p, id, terminal)
    } else {
        undef(c)
    }
}
fn acquire<'a>(c: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let p = c.get(c"p")?;
    let id = c.get(c"id")?;
    let w = c.get(c"workspace")?;
    if !w.truthy()? || has(p.get(c"active")?, id)? || sibling_live(c)? {
        return Err(fail(c, "workspace_busy")?);
    }
    then(
        delivery::acquire(
            p,
            w,
            id,
            cat(
                c,
                &[
                    text(c, "separation:")?,
                    string(c.get(c"input")?.get(c"separationId")?)?,
                ],
            )?,
        )?,
        c,
        |c, a| {
            let p = c.get(c"p")?;
            c.set(c"lease", a[0])?;
            let work = async_result(c, || {
                let work = then(delivery::materialize(p, c.get(c"id")?, a[0])?, c, |c, _| {
                    optional(
                        c.get(c"p")?,
                        c"claimPersistent",
                        &[
                            c.get(c"id")?,
                            c.get(c"workspace")?,
                            fields(c, &[("exclusive", flag(c, true)?)])?,
                        ],
                    )
                })?;
                let work = then(work, c, |c, _| {
                    optional(c.get(c"p")?, c"closePersistent", &[c.get(c"id")?])
                })?;
                let work = then(work, c, |c, a| {
                    if !a[0].optional(c"closed")?.is_true()? || sibling_live(c)? {
                        return Err(fail(c, "workspace_busy")?);
                    }
                    c.set(c"stopped", flag(c, true)?)?;
                    c.get(c"p")?
                        .get(c"capture")?
                        .call_plain(&[c.get(c"workspace")?.get(c"path")?])
                })?;
                then(work, c, |c, a| {
                    let p = c.get(c"p")?;
                    let l = c.get(c"lease")?;
                    let w = c.get(c"workspace")?;
                    let barrier = ec(
                        p,
                        c"recordWriterBarrier",
                        &[copy(
                            pick(
                                c.get(c"input")?,
                                &[c"sessionId", c"turnId", c"separationId"],
                            )?,
                            &[
                                ("workspaceId", w.get(c"id")?),
                                ("leaseId", l.get(c"id")?),
                                ("generation", l.get(c"generation")?),
                                ("code", a[0]),
                            ],
                        )?],
                    )?;
                    c.get(c"work")?.call_plain(&[fields(
                        c,
                        &[
                            ("barrier", barrier),
                            ("code", a[0]),
                            ("workspace", rc(p, c"workspace", &[w.get(c"id")?])?),
                            ("lease", l),
                        ],
                    )?])
                })
            })?;
            finally(work, c, |c, _| {
                let p = c.get(c"p")?;
                let l = c.get(c"lease")?;
                let current = lease(p, c.get(c"workspace")?.get(c"id")?)?;
                if current.optional(c"id")?.equals(l.get(c"id")?)?
                    && !current.get(c"state")?.is_string("released")?
                {
                    let stopped = c.get(c"stopped")?.truthy()?;
                    release_lease(
                        p,
                        l,
                        stopped || !live(p, c.get(c"id")?)?,
                        text(
                            c,
                            if stopped {
                                "separation_barrier_complete"
                            } else {
                                "separation_barrier_failed"
                            },
                        )?,
                    )?;
                }
                undef(c)
            })
        },
    )
}

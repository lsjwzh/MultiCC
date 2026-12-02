use super::*;
pub(super) fn acquire<'a>(p: L<'a>, w: L<'a>, id: L<'a>, request: L<'a>) -> Result<L<'a>> {
    async_result(p, || {
        let c = fields(
            p,
            &[("p", p), ("workspace", w), ("id", id), ("request", request)],
        )?;
        let attempt = async_result(p, || rc(p, c"acquire", &[w.get(c"id")?, id, request]))?;
        recover(attempt, c, |c, a| {
            let p = c.get(c"p")?;
            let e = a[0];
            if !e
                .optional(c"code")?
                .is_string("workspace_resident_capacity")?
            {
                return Err(e.throw_error());
            }
            let runtime = optional(p, c"hibernation", &[])?;
            if !callable(runtime.optional(c"reclaimForCapacity")?)? {
                return Err(e.throw_error());
            }
            let w = c.get(c"workspace")?;
            then(
                call(
                    runtime,
                    c"reclaimForCapacity",
                    &[fields(
                        c,
                        &[
                            ("dirId", w.get(c"dirId")?),
                            (
                                "excludeSessionIds",
                                array_of(c, &[owner(p, c.get(c"id")?)?.get(c"id")?])?,
                            ),
                            ("count", num(c, 1.)?),
                        ],
                    )?],
                )?,
                c,
                |c, a| {
                    let p = c.get(c"p")?;
                    let w = c.get(c"workspace")?;
                    let reclaimed = maintenance::reclaim(p, true)?;
                    event(
                        p,
                        "workspace_capacity_relief",
                        &[
                            ("sessionId", c.get(c"id")?),
                            ("dirId", w.get(c"dirId")?),
                            (
                                "considered",
                                or(a[0].optional(c"considered")?, num(c, 0.)?)?,
                            ),
                            (
                                "hibernated",
                                or(a[0].optional(c"hibernated")?, num(c, 0.)?)?,
                            ),
                            ("reclaimed", reclaimed.get(c"length")?),
                        ],
                    )?;
                    rc(
                        p,
                        c"acquire",
                        &[w.get(c"id")?, c.get(c"id")?, c.get(c"request")?],
                    )
                },
            )
        })
    })
}
fn directory_failure<'a>(c: L<'a>, reason: L<'a>) -> Result<L<'a>> {
    let p = c.get(c"p")?;
    let d = c.get(c"dir")?;
    let describe = deps(p)?.get(c"describeDirFailure")?;
    let desc = if callable(describe)? {
        describe.call(deps(p)?, &[reason])?
    } else {
        null(p)?
    };
    event(
        p,
        "workspace_directory_not_ready",
        &[
            ("sessionId", c.get(c"id")?),
            ("dirId", or(d.optional(c"id")?, null(p)?)?),
            ("dirPath", or(d.optional(c"path")?, null(p)?)?),
            ("reason", reason),
            ("fix", or(desc.optional(c"fix")?, null(p)?)?),
            (
                "permanent",
                flag(p, desc.optional(c"permanent")?.is_true()?)?,
            ),
        ],
    )?;
    let e = failure(p, "workspace_repository_not_ready")?;
    if desc.truthy()? {
        e.set(c"reason", reason)?;
        let line = call(
            string(or(desc.get(c"detail")?, text(p, "")?)?)?,
            c"split",
            &[text(p, "\n")?],
        )?
        .element(0)?;
        e.set(c"message", or(line, e.get(c"message")?)?)?;
        e.set(c"detail", or(desc.get(c"detail")?, null(p)?)?)?;
        e.set(c"fix", or(desc.get(c"fix")?, null(p)?)?)?;
        e.set(c"retryable", flag(p, !desc.get(c"permanent")?.is_true()?)?)?;
    }
    Ok(e)
}
pub(super) fn materialize<'a>(p: L<'a>, id: L<'a>, l: L<'a>) -> Result<L<'a>> {
    async_result(p, || {
        let source = owner(p, id)?;
        let d = dir(p, source)?;
        let c = fields(
            p,
            &[
                ("p", p),
                ("id", id),
                ("lease", l),
                ("source", source),
                ("dir", d),
            ],
        )?;
        let work = if source.get(c"workspaceState")?.is_string("planned")? {
            transition(p, l, "materializing")?;
            let work = then(dc(p, c"ensureDir", &[d])?, c, |c, a| {
                if !a[0].get(c"ok")?.truthy()? {
                    return Err(directory_failure(c, a[0].get(c"reason")?)?.throw_error());
                }
                let p = c.get(c"p")?;
                let d = c.get(c"dir")?;
                let r = c.get(c"source")?;
                dc(
                    p,
                    c"addWorktree",
                    &[
                        d.get(c"path")?,
                        r.get(c"id")?,
                        or(r.get(c"workspaceBaseCommit")?, d.get(c"baseBranch")?)?,
                        fields(c, &[("planned", flag(c, true)?)])?,
                    ],
                )
            })?;
            then(work, c, |c, a| {
                c.set(c"added", a[0])?;
                call(
                    deps(c.get(c"p")?)?.get(c"persistence")?,
                    c"mutate",
                    &[
                        text(c, "workspace.materialize")?,
                        function(c, "materialize", 1, 1, |c, a| {
                            let current = get(a[0], c.get(c"source")?.get(c"id")?)?;
                            call(
                                c.global()?.get(c"Object")?,
                                c"assign",
                                &[
                                    current,
                                    c.get(c"added")?,
                                    fields(
                                        c,
                                        &[
                                            ("workspaceState", text(c, "awake")?),
                                            ("workspaceId", c.get(c"lease")?.get(c"workspaceId")?),
                                        ],
                                    )?,
                                ],
                            )?;
                            undef(c)
                        })?,
                    ],
                )?;
                undef(c)
            })?
        } else {
            then(
                call(
                    dc(p, c"hibernation", &[])?,
                    c"ensureAwake",
                    &[source.get(c"id")?],
                )?,
                c,
                |c, a| {
                    if !a[0].get(c"ok")?.truthy()? {
                        return Err(fail(
                            c,
                            &s(or(
                                a[0].get(c"code")?,
                                text(c, "workspace_restore_failed")?,
                            )?)?,
                        )?);
                    }
                    undef(c)
                },
            )?
        };
        let work = then(work, c, |c, _| {
            let p = c.get(c"p")?;
            let current = owner(p, c.get(c"id")?)?;
            c.set(c"current", current)?;
            dc(
                p,
                c"validate",
                &[
                    c.get(c"dir")?.get(c"path")?,
                    current.get(c"worktreePath")?,
                    current.get(c"branch")?,
                    fields(c, &[("sessionId", current.get(c"id")?)])?,
                ],
            )
        })?;
        then(work, c, |c, a| {
            let p = c.get(c"p")?;
            let current = c.get(c"current")?;
            let valid = a[0];
            let degraded = valid.get(c"pathExists")?.truthy()?
                && in_strings(
                    valid.get(c"code")?,
                    &["WORKTREE_BRANCH_MISMATCH", "WORKTREE_NOT_REGISTERED"],
                )?;
            if !valid.get(c"ok")?.truthy()? && !degraded {
                return Err(fail(c, "workspace_materialization_unverified")?);
            }
            if degraded {
                event(
                    p,
                    "workspace_git_state_degraded_continuing",
                    &[
                        ("sessionId", c.get(c"id")?),
                        ("ownerId", current.get(c"id")?),
                        ("code", valid.get(c"code")?),
                    ],
                )?;
            }
            let pending = array(c)?;
            for arg in ["HEAD", "--git-common-dir"] {
                let v = call(
                    root(p)?,
                    c"exec",
                    &[
                        text(c, "git")?,
                        strings(c, &["rev-parse", arg])?,
                        fields(
                            c,
                            &[
                                ("cwd", current.get(c"worktreePath")?),
                                ("timeout", num(c, 15000.)?),
                            ],
                        )?,
                    ],
                )?;
                push(
                    pending,
                    then(v, c, |_, a| call(a[0].get(c"stdout")?, c"trim", &[]))?,
                )?;
            }
            then(all(pending)?, c, |c, a| {
                let p = c.get(c"p")?;
                let current = c.get(c"current")?;
                let common = real(
                    p,
                    path(
                        p,
                        c"resolve",
                        &[current.get(c"worktreePath")?, a[0].element(1)?],
                    )?,
                )?;
                rc(
                    p,
                    c"resident",
                    &[
                        c.get(c"lease")?,
                        fields(c, &[("head", a[0].element(0)?), ("commonDir", common)])?,
                    ],
                )?;
                dc(
                    p,
                    c"updateCwd",
                    &[c.get(c"id")?, current.get(c"worktreePath")?],
                )?;
                Ok(current)
            })
        })
    })
}
pub(super) fn before<'a>(p: L<'a>, descriptor: L<'a>) -> Result<L<'a>> {
    let id = descriptor.get(c"sessionId")?;
    let w = identify(p, id)?;
    if !w.truthy()? {
        return null(p);
    }
    let source = owner(p, id)?;
    if in_strings(source.get(c"workspaceState")?, &["hibernating", "thawing"])?
        || siblings(p, source.get(c"id")?, Some(id), false)?
    {
        return Err(fail(p, "workspace_busy")?);
    }
    let c = fields(
        p,
        &[
            ("p", p),
            ("id", id),
            ("workspace", w),
            ("descriptor", descriptor),
            ("materialized", flag(p, false)?),
        ],
    )?;
    then(
        acquire(p, w, id, descriptor.get(c"item")?.get(c"id")?)?,
        c,
        |c, a| {
            let p = c.get(c"p")?;
            let id = c.get(c"id")?;
            let d = c.get(c"descriptor")?;
            let permit = fields(
                c,
                &[
                    ("lease", a[0]),
                    ("sessionId", id),
                    ("deliveryId", d.get(c"item")?.get(c"id")?),
                    (
                        "releaseEvidence",
                        root(p)?
                            .get(c"native")?
                            .get(c"RustWorkspaceRelease")?
                            .construct(&[])?,
                    ),
                ],
            )?;
            c.set(c"permit", permit)?;
            c.set(c"lease", a[0])?;
            call(p.get(c"permits")?, c"add", &[permit])?;
            put(p.get(c"active")?, id, permit)?;
            let work = async_result(c, || {
                let work = then(
                    optional(p, c"claimPersistent", &[id, c.get(c"workspace")?])?,
                    c,
                    |c, _| materialize(c.get(c"p")?, c.get(c"id")?, c.get(c"lease")?),
                )?;
                let work = then(work, c, |c, _| {
                    let p = c.get(c"p")?;
                    c.set(c"materialized", flag(c, true)?)?;
                    c.get(c"permit")?.set(
                        c"startCode",
                        or(
                            get(
                                p.get(c"lastReleasedCode")?,
                                c.get(c"workspace")?.get(c"id")?,
                            )?,
                            null(c)?,
                        )?,
                    )?;
                    call(
                        root(p)?,
                        c"prepareRoleContext",
                        &[store(p)?, c.get(c"descriptor")?, deps(p)?],
                    )
                })?;
                then(work, c, |c, _| {
                    let p = c.get(c"p")?;
                    let acquired = employee_locks::acquire(p, c.get(c"id")?, c.get(c"permit")?)?;
                    if acquired.nullish()? {
                        admitted(c, &mut [])
                    } else {
                        then(acquired, c, admitted)
                    }
                })
            })?;
            recover(work, c, |c, a| {
                let p = c.get(c"p")?;
                c.set(c"deliveryError", a[0])?;
                let cleanup = employee_locks::release(p, c.get(c"permit")?, false)?;
                if cleanup.nullish()? {
                    cleanup_failed(c, &mut [])
                } else {
                    then(cleanup, c, cleanup_failed)
                }
            })
        },
    )
}
fn release_prelaunch<'a>(
    p: L<'a>,
    id: L<'a>,
    workspace: L<'a>,
    l: L<'a>,
    reason: L<'a>,
) -> Result<bool> {
    if let Err(e) = optional(p, c"parkPersistent", &[id, workspace]) {
        let _ = caught_value(p, e)?;
    }
    match release_lease(p, l, true, reason) {
        Ok(_) => Ok(true),
        Err(e) => {
            let err = caught_value(p, e)?;
            if err
                .optional(c"code")?
                .is_string("workspace_writer_active")?
            {
                if let Err(te) = transition(p, l, "uncertain") {
                    let _ = caught_value(p, te)?;
                }
                event(
                    p,
                    "workspace_prelaunch_release_deferred",
                    &[
                        ("sessionId", id),
                        ("workspaceId", l.get(c"workspaceId")?),
                        ("leaseId", l.get(c"id")?),
                        ("reason", reason),
                        ("code", err.get(c"code")?),
                    ],
                )?;
                return Ok(false);
            }
            Err(err.throw_error())
        }
    }
}
fn admitted<'a>(c: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let p = c.get(c"p")?;
    let permit = c.get(c"permit")?;
    if permit.optional(c"employeeLockAttempted")?.truthy()? {
        if closed(p)? || !active(p, c.get(c"id")?)?.equals(permit)? {
            return Err(fail(p, "workspace_admission_stale")?);
        }
        let own = c.get(c"lease")?;
        let current = lease(p, own.get(c"workspaceId")?)?;
        if !current.optional(c"id")?.equals(own.get(c"id")?)?
            || !in_strings(current.optional(c"state")?, &["reserved", "materializing"])?
        {
            return Err(fail(p, "workspace_admission_stale")?);
        }
    }
    disarm(p, c.get(c"id")?)?;
    c.get(c"descriptor")?
        .get(c"opts")?
        .set(c"workspacePermit", c.get(c"permit")?)?;
    methods(c, &[("complete", 1, complete)])
}
fn cleanup_failed<'a>(c: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let p = c.get(c"p")?;
    let l = c.get(c"lease")?;
    let error = c.get(c"deliveryError")?;
    let materialized = c.get(c"materialized")?.truthy()?;
    let reason = text(
        c,
        if materialized {
            "prelaunch_failed"
        } else {
            "materialization_failed"
        },
    )?;
    if !closed(p)? {
        let current = lease(p, l.get(c"workspaceId")?)?;
        if current.optional(c"id")?.equals(l.get(c"id")?)? {
            if !materialized
                && !error.get(c"code")?.is_string("workspace_busy")?
                && exists(p, c.get(c"workspace")?.get(c"path")?)?
            {
                rc(p, c"retain", &[l, reason])?;
            }
            release_prelaunch(p, c.get(c"id")?, c.get(c"workspace")?, l, reason)?;
        }
    }
    if active(p, c.get(c"id")?)?.equals(c.get(c"permit")?)? {
        delete(p.get(c"active")?, c.get(c"id")?)?;
    }
    Err(error.throw_error())
}
fn complete<'a>(c: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let p = c.get(c"p")?;
    let w = c.get(c"workspace")?.get(c"id")?;
    let l = c.get(c"lease")?;
    if a[0].get(c"accepted")?.truthy()?
        && !lease(p, w)?.optional(c"state")?.is_string("reserved")?
    {
        if lease(p, w)?.optional(c"state")?.is_string("starting")? {
            transition(p, l, "running")?;
        }
        return undef(c);
    }
    let current = lease(p, w)?;
    if in_strings(current.optional(c"state")?, &["reserved", "materializing"])? {
        let cleanup = employee_locks::release(p, c.get(c"permit")?, false)?;
        return if cleanup.nullish()? {
            complete_released(c, &mut [])
        } else {
            then(cleanup, c, complete_released)
        };
    } else if current.truthy()? && !current.get(c"state")?.is_string("released")? {
        transition(p, l, "uncertain")?;
    }
    undef(c)
}
fn complete_released<'a>(c: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let p = c.get(c"p")?;
    release_prelaunch(
        p,
        c.get(c"id")?,
        c.get(c"workspace")?,
        c.get(c"lease")?,
        text(c, "prelaunch_rejected")?,
    )?;
    if active(p, c.get(c"id")?)?.equals(c.get(c"permit")?)? {
        delete(p.get(c"active")?, c.get(c"id")?)?;
    }
    undef(c)
}
pub(super) fn assert_permit<'a>(p: L<'a>, id: L<'a>, opts: L<'a>) -> Result<()> {
    if !applicable(record(p, id)?)? {
        return Ok(());
    }
    let v = opts.optional(c"workspacePermit")?;
    if !has(p.get(c"permits")?, v)?
        || !v.get(c"sessionId")?.equals(id)?
        || !v.get(c"deliveryId")?.equals(opts.get(c"deliveryId")?)?
        || !lease(p, v.get(c"lease")?.get(c"workspaceId")?)?
            .optional(c"id")?
            .equals(v.get(c"lease")?.get(c"id")?)?
    {
        return Err(fail(p, "workspace_admission_required")?);
    }
    if !in_strings(
        lease(p, v.get(c"lease")?.get(c"workspaceId")?)?.get(c"state")?,
        &["reserved", "starting", "running"],
    )? {
        return Err(fail(p, "workspace_lease_unavailable")?);
    }
    Ok(())
}
pub(super) fn fence(v: L<'_>) -> Result<L<'_>> {
    let l = v.get(c"lease")?;
    fields(
        v,
        &[
            ("sessionId", v.get(c"sessionId")?),
            ("workspaceId", l.get(c"workspaceId")?),
            ("leaseId", l.get(c"id")?),
            ("epoch", l.get(c"epoch")?),
            ("generation", l.get(c"generation")?),
        ],
    )
}
pub(super) fn activity<'a>(p: L<'a>, id: L<'a>, kind: L<'a>) -> Result<L<'a>> {
    let v = active(p, id)?;
    if !v.truthy()? {
        if applicable(record(p, id)?)? {
            return Err(fail(p, "workspace_admission_required")?);
        }
        return undef(p);
    }
    v.set(c"fenceNeedsBump", kind)?;
    let version = sc(
        p,
        c"writerFenceActivity",
        &[copy(fence(v)?, &[("writerKind", kind)])?],
    )?;
    v.set(c"fenceNeedsBump", null(p)?)?;
    Ok(version)
}
pub(super) fn acquire_writer<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let v = active(p, a[0])?;
    if !v.truthy()? {
        if applicable(record(p, a[0])?)? {
            return Err(fail(p, "workspace_admission_required")?);
        }
        return null(p);
    }
    let writer = copy(
        fence(v)?,
        &[
            ("writerId", uuid(p)?),
            ("writerKind", with_default(a[1], text(p, "session")?)?),
        ],
    )?;
    sc(p, c"writerLeaseAcquire", &[writer])?;
    Ok(writer)
}
pub(super) fn annotate<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    if !a[1].truthy()? || !integer(a[2])? || a[2].number()? <= 0. {
        return undef(p);
    }
    if let Err(e) = sc(
        p,
        c"writerLeaseAnnotatePid",
        &[copy(a[1], &[("pid", a[2])])?],
    ) {
        let e = caught_value(p, e)?;
        if !e.get(c"code")?.is_string("writer_lease_stale")? {
            event(
                p,
                "workspace_writer_pid_annotate_failed",
                &[("sessionId", a[0]), ("code", e.get(c"code")?)],
            )?;
        }
    }
    undef(p)
}
pub(super) fn finish_writer<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let writer = a[1];
    if !writer.truthy()? {
        return undef(p);
    }
    let v = active(p, a[0])?;
    let result = (|| {
        sc(p, c"writerLeaseRelease", &[writer])?;
        let pending = v.optional(c"pendingWriterReleases")?;
        if !pending.nullish()? {
            delete(pending, writer.get(c"writerId")?)?;
        }
        Ok(())
    })();
    if let Err(e) = result {
        let e = caught_value(p, e)?;
        if v.truthy()?
            && v.get(c"lease")?
                .get(c"id")?
                .equals(writer.get(c"leaseId")?)?
        {
            if !v.get(c"pendingWriterReleases")?.truthy()? {
                v.set(c"pendingWriterReleases", map(p)?)?;
            }
            put(
                v.get(c"pendingWriterReleases")?,
                writer.get(c"writerId")?,
                writer,
            )?;
        }
        event(
            p,
            "workspace_writer_lease_release_failed",
            &[("sessionId", a[0]), ("code", e.get(c"code")?)],
        )?;
    }
    undef(p)
}
pub(super) fn starting<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    assert_permit(p, a[0], with_default(a[1], obj(p)?)?)?;
    let v = active(p, a[0])?;
    if v.truthy()? {
        activity(p, a[0], text(p, "session")?)?;
        if a[2].truthy()? && v.get(c"evidenceBound")?.truthy()? {
            ec(p, c"attempt", &[v.get(c"turnId")?, a[2]])?;
        }
        v.set(c"attemptId", or(a[2], null(p)?)?)?;
        transition(p, v.get(c"lease")?, "starting")?;
    }
    undef(p)
}
pub(super) fn spawned<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let v = active(p, a[0])?;
    if v.truthy()? {
        rc(
            p,
            c"transition",
            &[
                v.get(c"lease")?,
                text(p, "running")?,
                fields(p, &[("pid", or(a[1].optional(c"pid")?, null(p)?)?)])?,
            ],
        )?;
    }
    undef(p)
}
pub(super) fn bind_turn<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    assert_permit(p, a[0], with_default(a[1], obj(p)?)?)?;
    let v = active(p, a[0])?;
    if v.truthy()? {
        v.set(c"turnId", a[2])?;
        if a[3].truthy()? {
            let w = rc(p, c"workspace", &[v.get(c"lease")?.get(c"workspaceId")?])?;
            let source = owner(p, a[0])?;
            let start = v.get(c"startCode")?;
            ec(
                p,
                c"begin",
                &[fields(
                    p,
                    &[
                        ("sessionId", a[0]),
                        ("turnId", a[2]),
                        ("taskId", a[3]),
                        ("receiptId", or(a[1].get(c"taskShellReceiptId")?, null(p)?)?),
                        (
                            "roleSnapshotId",
                            or(a[1].get(c"taskRoleSnapshotId")?, null(p)?)?,
                        ),
                        ("workspaceId", w.get(c"id")?),
                        ("workspacePath", w.get(c"path")?),
                        (
                            "baseRef",
                            if w.get(c"baseRef")?.truthy()? {
                                w.get(c"baseRef")?
                            } else {
                                or(dir(p, source)?.get(c"baseBranch")?, text(p, "main")?)?
                            },
                        ),
                        (
                            "startCodeRevision",
                            or(start.optional(c"revision")?, null(p)?)?,
                        ),
                        ("startHead", or(start.optional(c"head")?, null(p)?)?),
                        ("startDirty", coalesce(start.optional(c"dirty")?, null(p)?)?),
                        (
                            "startObservationError",
                            or(v.get(c"startObservationError")?, null(p)?)?,
                        ),
                    ],
                )?],
            )?;
            v.set(c"evidenceBound", flag(p, true)?)?;
        }
    }
    undef(p)
}

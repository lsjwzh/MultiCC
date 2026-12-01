//! Composition owns blocker ordering, Git recovery and lifecycle publication.
//! Live JS ports are retained for stream/process handles, persistence callbacks
//! and the existing Git queue; they can disappear when those owners move native.
use super::*;

pub(super) const DURABLE_STALE: f64 = 6. * 60. * 60. * 1000.;
fn deps(c: L<'_>) -> Result<L<'_>> {
    c.get(c"deps")
}
fn exists<'a>(c: L<'a>, r: L<'a>) -> Result<bool> {
    let path = r.get(c"worktreePath")?;
    Ok(path.truthy()? && call(c.get(c"ports")?, c"existsSync", &[path])?.truthy()?)
}
fn context<'a>(p: L<'a>, a: &[L<'a>]) -> Result<L<'a>> {
    fields(
        p,
        &[
            ("ports", p.get(c"ports")?),
            ("deps", deps(p)?),
            ("id", a[0]),
            ("record", a[1]),
        ],
    )
}
fn add(c: L<'_>, existing: bool) -> Result<L<'_>> {
    let r = c.get(c"record")?;
    let d = c.get(c"dir")?;
    let options = fields(
        c,
        &[
            ("sessionId", r.get(c"id")?),
            ("syncFromBase", flag(c, true)?),
        ],
    )?;
    if existing {
        options.set(c"requireExistingBranch", flag(c, true)?)?;
    }
    deps(c)?.get(c"gitWorktreeAdd")?.call_plain(&[
        d.get(c"path")?,
        r.get(c"id")?,
        d.get(c"baseBranch")?,
        options,
    ])
}
fn blocker(c: L<'_>, name: &str) -> Result<()> {
    push(c.get(c"blockers")?, text(c, name)?)
}
fn after_durable<'a>(c: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    if a[0].truthy()? {
        blocker(c, "durable_work")?;
    }
    let d = deps(c)?;
    let host = d.get(c"sessionWorkHost")?;
    if !host.nullish()? && call(host, c"isRunActive", &[c.get(c"id")?])?.truthy()? {
        blocker(c, "running_task")?;
    }
    let r = c.get(c"record")?;
    if !exists(c, r)? {
        return c.get(c"blockers");
    }
    // Only Promise rejection is swallowed here, matching the old .catch port.
    let state = d
        .get(c"gitWorktreeMergeState")?
        .call_plain(&[get(d.get(c"directories")?, r.get(c"dirId")?)?, r])?;
    let state = call(
        state,
        c"catch",
        &[function(c, "unknownGitState", 0, 1, |c, _| null(c))?],
    )?;
    then(state, c, |c, a| {
        if !a[0].truthy()? {
            blocker(c, "git_state_unknown")?;
        } else if a[0].get(c"conflict")?.truthy()? {
            blocker(c, "git_conflict")?;
        }
        c.get(c"blockers")
    })
}
fn blockers<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(p, || {
        let c = context(p, a)?;
        c.set(c"blockers", array(c)?)?;
        let d = deps(c)?;
        let id = a[0];
        let r = a[1];
        let chat = get(d.get(c"chatSessions")?, id)?;
        let stream = call(d.get(c"chatStream")?, c"status", &[id])?;
        let invalid = d.get(c"invalidSessions")?;
        if has(invalid, id)? {
            if get(d.get(c"directories")?, r.get(c"dirId")?)?.truthy()? && exists(c, r)? {
                delete(invalid, id)?;
            } else {
                blocker(c, "invalid_session")?;
            }
        }
        let lease = (|| {
            let admission = d.get(c"getWorkspaceAdmission")?.call_plain(&[])?;
            let method = admission.optional(c"hasActiveLease")?;
            Ok::<bool, napi::Error>(!method.nullish()? && method.call(admission, &[id])?.truthy()?)
        })();
        match lease {
            Ok(true) => blocker(c, "workspace_lease")?,
            Ok(false) => {}
            Err(e) => {
                caught_value(c, e)?;
                blocker(c, "workspace_lease_unknown")?;
            }
        }
        if call(d.get(c"defaultRepoActor")?, c"isLeased", &[id])?.truthy()? {
            blocker(c, "repo_lease")?;
        }
        if call(
            c.get(c"ports")?.get(c"native")?,
            c"sessionRuntimeIsChatStateBusy",
            &[chat],
        )?
        .truthy()?
        {
            blocker(c, "active_cli")?;
        }
        if stream.optional(c"busy")?.truthy()? || stream.optional(c"queued")?.truthy()? {
            blocker(c, "active_stream")?;
        }
        let background = d.get(c"backgroundTaskRuntime")?;
        let process_tasks = background.get(c"hasProcessBackgroundTasks")?;
        let background_tasks = if process_tasks.truthy()? {
            process_tasks
        } else {
            background.get(c"hasLiveBackgroundTasks")?
        };
        if background_tasks.call_plain(&[id])?.truthy()? {
            blocker(c, "background_task")?;
        }
        if call(d.get(c"waitInjector")?, c"hasWait", &[id])?.truthy()? {
            blocker(c, "pending_wait")?;
        }
        let stale = or(
            c.global()?
                .get(c"process")?
                .get(c"env")?
                .get(c"MULTICC_HIBERNATE_DURABLE_STALE_MS")?,
            num(c, DURABLE_STALE)?,
        )?
        .explicit_number()?;
        let orchestration = d.get(c"orchestrationRuntime")?;
        if orchestration.truthy()? {
            then(
                call(
                    orchestration,
                    c"hasSessionActivity",
                    &[id, fields(c, &[("staleMs", num(c, stale)?)])?],
                )?,
                c,
                after_durable,
            )
        } else {
            after_durable(c, &mut [flag(c, false)?])
        }
    })
}
pub(super) fn create<'a>(ports: L<'a>, d: L<'a>) -> Result<L<'a>> {
    let p = fields(ports, &[("ports", ports), ("deps", d)])?;
    let o = pick(
        d,
        &[
            c"records",
            c"directories",
            c"persistence",
            c"loadHistory",
            c"logger",
        ],
    )?;
    let git = defaulted_methods(
        p,
        &[
            ("inspect", 2, 2, |p, a| {
                async_result(p, || {
                    let r = a[1];
                    if !a[0].truthy()?
                        || !r.get(c"worktreePath")?.truthy()?
                        || !r.get(c"branch")?.truthy()?
                    {
                        return fields(
                            p,
                            &[
                                ("pathExists", flag(p, false)?),
                                ("branchExists", flag(p, false)?),
                                ("valid", flag(p, false)?),
                            ],
                        );
                    }
                    then(
                        deps(p)?.get(c"gitWorktreeValidate")?.call_plain(&[
                            a[0].get(c"path")?,
                            r.get(c"worktreePath")?,
                            r.get(c"branch")?,
                            fields(p, &[("sessionId", r.get(c"id")?)])?,
                        ])?,
                        p,
                        |p, a| {
                            fields(
                                p,
                                &[
                                    ("pathExists", a[0].get(c"pathExists")?),
                                    ("branchExists", a[0].get(c"branchExists")?),
                                    ("valid", a[0].get(c"ok")?),
                                    ("code", a[0].get(c"code")?),
                                ],
                            )
                        },
                    )
                })
            }),
            ("detach", 2, 2, |p, a| {
                let r = a[1];
                deps(p)?.get(c"gitWorktreeDetach")?.call_plain(&[
                    a[0].get(c"path")?,
                    r.get(c"worktreePath")?,
                    r.get(c"branch")?,
                    fields(p, &[("sessionId", r.get(c"id")?)])?,
                ])
            }),
            ("thaw", 2, 2, |p, a| {
                async_result(p, || {
                    let c = context(p, a)?;
                    c.set(c"dir", a[0])?;
                    recover(async_result(c, || add(c, true))?, c, |c, a| {
                        if !a[0]
                            .optional(c"code")?
                            .is_string("WORKTREE_BRANCH_MISSING")?
                        {
                            return Err(a[0].throw_error());
                        }
                        add(c, false)
                    })
                })
            }),
        ],
    )?;
    o.set(c"git", git)?;
    o.set(
        c"inspectBlockers",
        function(p, "inspectBlockers", 2, 2, blockers)?,
    )?;
    o.set(
        c"closePersistent",
        function(p, "closePersistent", 2, 2, |p, a| {
            async_result(p, || {
                let c = context(p, a)?;
                let stream = deps(c)?.get(c"chatStream")?;
                let claim = stream.get(c"claimWorkspace")?;
                let pending = if claim.nullish()? {
                    undef(c)?
                } else {
                    claim.call(
                        stream,
                        &[
                            a[0],
                            fields(
                                c,
                                &[
                                    ("id", a[1].get(c"workspaceId")?),
                                    ("path", a[1].get(c"worktreePath")?),
                                ],
                            )?,
                            fields(c, &[("exclusive", flag(c, true)?)])?,
                        ],
                    )?
                };
                then(pending, c, |c, _| {
                    call(
                        deps(c)?.get(c"chatStream")?,
                        c"closeAndWait",
                        &[c.get(c"id")?],
                    )
                })
            })
        })?,
    )?;
    o.set(
        c"updateChatCwd",
        function(p, "updateChatCwd", 2, 2, |p, a| {
            let chat = get(deps(p)?.get(c"chatSessions")?, a[0])?;
            if chat.truthy()? {
                chat.set(c"cwd", a[1])?;
            }
            undef(p)
        })?,
    )?;
    o.set(
        c"pathExists",
        function(p, "pathExists", 1, 1, |p, a| flag(p, exists(p, a[0])?))?,
    )?;
    let env = p.global()?.get(c"process")?.get(c"env")?;
    for (key, source) in [
        (c"idleMs", c"MULTICC_SESSION_HIBERNATE_IDLE_MS"),
        (c"intervalMs", c"MULTICC_SESSION_HIBERNATE_INTERVAL_MS"),
        (
            c"startupDelayMs",
            c"MULTICC_SESSION_HIBERNATE_STARTUP_DELAY_MS",
        ),
        (c"batchSize", c"MULTICC_SESSION_HIBERNATE_BATCH_SIZE"),
        (c"awakeLimit", c"MULTICC_WORKSPACE_AWAKE_LIMIT"),
    ] {
        o.set(key, env.get(source)?)?;
    }
    o.set(
        c"onEvent",
        function(p, "onEvent", 1, 1, |p, a| {
            let d = deps(p)?;
            let event = a[0];
            call(
                d.get(c"logger")?,
                c"info",
                &[text(p, "session_workspace_lifecycle")?, event],
            )?;
            let id = event.get(c"sessionId")?;
            let r = if id.truthy()? {
                get(d.get(c"records")?, id)?
            } else {
                id
            };
            let dir = r.optional(c"dirId")?;
            if dir.truthy()? {
                d.get(c"workspaceBroadcast")?.call_plain(&[dir, event])?;
            }
            if event.get(c"action")?.is_string("hibernate")?
                && event.get(c"status")?.is_string("success")?
            {
                let admission = d.get(c"getWorkspaceAdmission")?.call_plain(&[])?;
                let reconcile = admission.optional(c"reconcileResidency")?;
                if !reconcile.nullish()? {
                    reconcile.call(admission, &[])?;
                }
            }
            undef(p)
        })?,
    )?;
    o.set(
        c"metric",
        function(p, "metric", 1, 1, |p, a| {
            call(deps(p)?.get(c"metrics")?, c"inc", &[a[0]])
        })?,
    )?;
    runtime(ports, o)
}

//! Task-shell composition owner. Live records are never serialized: callbacks,
//! persistence transactions and Promise continuations retain their V8 identity.
use crate::host_api::*;
use napi_derive::napi;
use std::ffi::CStr;

fn dep<'a>(s: L<'a>, k: &CStr, a: &[L<'a>]) -> Result<L<'a>> {
    call(s.get(c"deps")?, k, a)
}
fn port<'a>(s: L<'a>, k: &CStr, a: &[L<'a>]) -> Result<L<'a>> {
    call(s.get(c"ports")?, k, a)
}
fn opt<'a>(v: L<'a>, k: &CStr, a: &[L<'a>]) -> Result<L<'a>> {
    if v.nullish()? || v.get(k)?.nullish()? {
        undef(v)
    } else {
        call(v, k, a)
    }
}
fn or<'a>(v: L<'a>, d: L<'a>) -> Result<L<'a>> {
    Ok(if v.truthy()? { v } else { d })
}
fn key<'a>(v: L<'a>, k: L<'a>) -> Result<L<'a>> {
    if v.nullish()? {
        undef(v)
    } else {
        v.get_key(k)
    }
}
fn rows(v: L<'_>) -> Result<Vec<L<'_>>> {
    let mut out = vec![];
    v.for_each(|r| {
        out.push(r);
        Ok(())
    })?;
    Ok(out)
}
fn record<'a>(s: L<'a>, id: L<'a>) -> Result<L<'a>> {
    call(s.get(c"deps")?.get(c"records")?, c"get", &[id])
}
fn board(s: L<'_>) -> Result<L<'_>> {
    opt(
        opt(s.get(c"deps")?, c"getTaskBoard", &[])?,
        c"getBoard",
        &[],
    )
}
fn history(s: L<'_>) -> Result<L<'_>> {
    or(
        s.get(c"deps")?.get(c"displayHistory")?,
        s.get(c"deps")?.get(c"loadHistory")?,
    )
}
fn fail(s: L<'_>, code: &str) -> napi::Error {
    match text(s, code).and_then(|code| port(s, c"failure", &[code])) {
        Ok(e) => e.throw_error(),
        Err(e) => e,
    }
}
fn store(s: L<'_>) -> Result<L<'_>> {
    if !s.get(c"store")?.truthy()? {
        s.set(
            c"store",
            port(s, c"createStore", &[s.get(c"deps")?.get(c"file")?])?,
        )?;
    }
    s.get(c"store")
}
fn get<'a>(s: L<'a>, kind: &str, id: L<'a>) -> Result<L<'a>> {
    call(store(s)?, c"get", &[text(s, kind)?, id])
}
fn pending<'a>(s: L<'a>, id: L<'a>) -> Result<L<'a>> {
    if s.get(c"deps")?.get(c"pendingUserInput")?.truthy()? {
        dep(s, c"pendingUserInput", &[id])
    } else {
        or(
            record(s, id)?
                .optional(c"taskState")?
                .optional(c"pendingUserInput")?,
            null(s)?,
        )
    }
}
fn read_pending<'a>(s: L<'a>, id: L<'a>) -> Result<L<'a>> {
    if s.get(c"deps")?.get(c"pendingUserInputAsync")?.truthy()? {
        dep(s, c"pendingUserInputAsync", &[id])
    } else {
        pending(s, id)
    }
}
fn turn<'a>(s: L<'a>, id: L<'a>, p: L<'a>) -> Result<L<'a>> {
    let p = if p.undefined()? { pending(s, id)? } else { p };
    if p.truthy()? && !p.get(c"resolved")?.is_true()? && p.get(c"turnId")?.truthy()? {
        return p.get(c"turnId");
    }
    let live = dep(s, c"getChatState", &[id])?;
    if live.optional(c"isStreaming")?.truthy()? || live.optional(c"claudeProc")?.truthy()? {
        or(live.get(c"_activeTurn")?.optional(c"turnId")?, null(s)?)
    } else {
        null(s)
    }
}
fn owns<'a>(s: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let v = call(runtime(s)?, c"owns", &[id])?;
    if v.truthy()? {
        return Ok(v);
    }
    let task = record(s, id)?.optional(c"taskBoundTaskId")?;
    let candidate = if task.truthy()? {
        let pattern = s
            .global()?
            .get(c"RegExp")?
            .construct(&[text(s, "^tsk_")?])?;
        let suffix = call(task, c"replace", &[pattern, text(s, "")?])?;
        id.is_string(&format!("task-{}", fold_string(suffix)?))?
    } else {
        false
    };
    if candidate {
        fields(s, &[("unavailable", flag(s, true)?)])
    } else {
        null(s)
    }
}
fn open<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    if owns(s, a[0])?.optional(c"unavailable")?.truthy()? {
        return Err(fail(s, "task_shell_state_unavailable"));
    }
    call(runtime(s)?, c"openForSession", &[a[0]])
}
fn snapshot<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let f = s.get(c"deps")?.get(c"snapshotTaskHistory")?;
    if f.truthy()? {
        return f.call_plain(a);
    }
    port(
        s,
        c"snapshotHistory",
        &[
            a[1],
            dep(s, c"loadHistory", &[a[0]])?,
            fields(s, &[("activeTurnId", with_default(a[2], null(s)?)?)])?,
        ],
    )
}
fn runtime(s: L<'_>) -> Result<L<'_>> {
    if s.get(c"runtime")?.truthy()? {
        return s.get(c"runtime");
    }
    let st = store(s)?;
    s.set(c"candidates", port(s, c"createCandidates", &[st])?)?;
    let p = fields(
        s,
        &[
            ("store", st),
            ("unifiedAdmission", flag(s, true)?),
            ("taskFirst", flag(s, true)?),
        ],
    )?;
    for k in [c"taskShortCode", c"defaultTaskRuntime", c"taskGraphContext"] {
        p.set(k, s.get(c"deps")?.get(k)?)?;
    }
    p.set(c"getHistory", s.get(c"deps")?.get(c"loadHistory")?)?;
    p.set(c"getLiveState", s.get(c"deps")?.get(c"getChatState")?)?;
    for k in [
        c"prepareExecution",
        c"captureForkBaseline",
        c"captureIndependentBaseline",
    ] {
        p.set(k, s.get(c"workspace")?.get(k)?)?;
    }
    let callbacks = methods(
        s,
        &[
            ("getRecord", 1, |s, a| record(s, a[0])),
            ("getDirectory", 1, |s, a| {
                opt(s.get(c"deps")?.get(c"directories")?, c"get", a)
            }),
            ("taskDirectory", 1, |s, a| {
                port(
                    s,
                    c"taskDirId",
                    &[call(dep(s, c"getTaskBoard", &[])?, c"getBoard", &[])?, a[0]],
                )
            }),
            ("validateTaskRuntime", 2, |s, a| {
                let v = spread(a[1])?;
                v.set(
                    c"dir",
                    call(s.get(c"deps")?.get(c"directories")?, c"get", &[a[0]])?,
                )?;
                v.set(c"kind", text(s, "chat")?)?;
                v.set(c"validateOnly", flag(s, true)?)?;
                dep(s, c"createSessionRecord", &[v])
            }),
            ("pendingUserInput", 1, |s, a| pending(s, a[0])),
            ("snapshotTaskHistory", 3, snapshot),
            ("purgeShellAttribution", 1, |s, a| {
                call(operations(s)?, c"purgeShell", a)
            }),
            ("applyAttributionOverlay", 1, |s, a| {
                Ok(
                    s.catch(|| call(operations(s)?.get(c"overlay")?, c"apply", a))?
                        .unwrap_or(a[0]),
                )
            }),
            ("getExecution", 1, execution),
            ("getTask", 1, |s, a| {
                or(key(board(s)?.optional(c"tasks")?, a[0])?, null(s)?)
            }),
            ("isDeletedTask", 1, |s, a| {
                opt(board(s)?.optional(c"deletedTaskIds")?, c"includes", a)
            }),
            ("deletedAmong", 1, |s, a| {
                async_result(s, || {
                    let b = board(s)?;
                    if !b.truthy()? {
                        return null(s);
                    }
                    port(
                        s,
                        c"taskDomainAsync",
                        &[fields(
                            s,
                            &[
                                ("op", text(s, "deletedAmong")?),
                                ("board", b),
                                ("ids", a[0]),
                            ],
                        )?],
                    )
                })
            }),
            ("isTaskLifecycleBusy", 1, |s, a| {
                opt(
                    opt(s.get(c"deps")?, c"getTaskBoard", &[])?,
                    c"isTaskLifecycleBusy",
                    a,
                )
            }),
            ("hasBackground", 1, |s, a| {
                opt(s.get(c"deps")?, c"hasBackground", a)
            }),
            ("isWorkspaceBusy", 1, |s, a| {
                opt(s.get(c"workspace")?, c"busy", a)
            }),
            ("syncSessionEmployee", 4, |s, a| {
                let ctx = fields(
                    s,
                    &[
                        ("sid", a[0]),
                        ("empId", a[1]),
                        ("snapshot", a[2]),
                        ("version", a[3]),
                    ],
                )?;
                dep(
                    s,
                    c"persistRecords",
                    &[
                        text(s, "task-employee.assign")?,
                        function(ctx, "assignSessionEmployee", 1, 1, |c, args| {
                            let rec = call(args[0], c"get", &[c.get(c"sid")?])?;
                            if rec.truthy()? {
                                rec.assign(c"assigneeEmployeeId", c.get(c"empId")?)?;
                                rec.assign(c"assigneeSnapshot", c.get(c"snapshot")?)?;
                                rec.assign(c"employeeAssignmentVersion", c.get(c"version")?)?;
                            }
                            undef(c)
                        })?,
                    ],
                )?;
                opt(s.get(c"deps")?, c"onStateTargetChanged", &[a[0]])?;
                undef(s)
            }),
            ("discardExecution", 2, discard),
            ("deliveryEvidence", 2, |s, a| {
                opt(
                    opt(s.get(c"deps")?, c"getWorkspaceAdmission", &[])?,
                    c"deliveryEvidence",
                    a,
                )
            }),
            ("verifyDeliveryBaseline", 2, |s, a| {
                let r = record(s, a[1])?;
                let cwd = if r.truthy()? {
                    call(
                        s.get(c"deps")?.get(c"directories")?,
                        c"get",
                        &[r.get(c"dirId")?],
                    )?
                    .optional(c"path")?
                } else {
                    r
                };
                opt(
                    opt(s.get(c"deps")?, c"getWorkspaceAdmission", &[])?,
                    c"verifyBaseline",
                    &[a[0], cwd],
                )
            }),
            ("withSeparationBarrier", 2, |s, a| {
                opt(
                    opt(s.get(c"deps")?, c"getWorkspaceAdmission", &[])?,
                    c"withSeparationBarrier",
                    a,
                )
            }),
            ("recordSeparationApplication", 1, |s, a| {
                opt(
                    opt(s.get(c"deps")?, c"getWorkspaceAdmission", &[])?,
                    c"recordSeparationApplication",
                    a,
                )
            }),
            ("transferWorkspace", 1, |s, a| {
                if !s.get(c"transfer")?.truthy()? {
                    let d = s.get(c"deps")?;
                    let p = fields(
                        s,
                        &[
                            ("records", d.get(c"records")?),
                            ("directories", d.get(c"directories")?),
                            ("log", or(d.get(c"log")?, s.global()?.get(c"console")?)?),
                            (
                                "persistence",
                                methods(s, &[("mutate", 2, |s, a| dep(s, c"persistRecords", a))])?,
                            ),
                        ],
                    )?;
                    s.set(c"transfer", port(s, c"createTransfer", &[p])?)?;
                }
                s.get(c"transfer")?.call_plain(a)
            }),
            ("movePendingUserInput", 3, |s, a| {
                opt(opt(s.get(c"deps")?, c"getWorkHost", &[])?, c"moveInput", a)
            }),
            ("createExecution", 2, create_execution),
            ("indexTask", 1, |s, a| {
                call(dep(s, c"getTaskBoard", &[])?, c"registerShellTask", a)
            }),
            ("evictTaskForCapacity", 4, |s, a| {
                call(dep(s, c"getTaskBoard", &[])?, c"evictOldestSafeTask", a)
            }),
            ("cancel", 2, |s, a| {
                async_result(s, || {
                    let c = fields(s, &[("s", s), ("id", a[0]), ("turn", a[1])])?;
                    then(read_pending(s, a[0])?, c, |c, a| {
                        let s = c.get(c"s")?;
                        if !turn(s, c.get(c"id")?, a[0])?.equals(c.get(c"turn")?)? {
                            return Err(fail(s, "stale_control"));
                        }
                        call(
                            dep(s, c"getWorkHost", &[])?,
                            c"cancelActiveTurn",
                            &[
                                c.get(c"id")?,
                                fields(
                                    s,
                                    &[
                                        ("source", text(s, "task-shell")?),
                                        ("reason", text(s, "user_cancelled")?),
                                    ],
                                )?,
                            ],
                        )
                    })
                })
            }),
        ],
    )?;
    p.spread_from(callbacks)?;
    for (k, n) in [
        (c"onStateTargetChanged", 1),
        (c"onSeparationChanged", 1),
        (c"onRelationChanged", 1),
        (c"appendHistory", 2),
        (c"hideHistory", 2),
    ] {
        p.set(
            k,
            function(s, "optionalPort", n, n, move |s, a| {
                opt(s.get(c"deps")?, k, a)
            })?,
        )?;
    }
    for (k, target) in [(c"send", c"deliver"), (c"dispatch", c"dispatch")] {
        let env = crate::host_methods::env(s);
        p.set(
            k,
            crate::host_methods::raw(
                s,
                crate::host_methods::variadic_method(&env, s, "forward", 0, move |s, a| {
                    dep(s, target, a)
                })?
                .raw(),
            ),
        )?;
    }
    let rt = port(s, c"createRuntime", &[p])?;
    s.set(c"runtime", rt)?;
    Ok(rt)
}

fn short(v: L<'_>, limit: f64) -> Result<L<'_>> {
    if v.nullish()? {
        return text(v, "");
    }
    let t = if v.kind()? == sys::ValueType::napi_string {
        v
    } else {
        match v.catch(|| json_call(v, c"stringify", v))? {
            Some(t) => t,
            None => string(v)?,
        }
    };
    call(t, c"slice", &[num(v, 0.)?, num(v, limit)?])
}
fn short_null(v: L<'_>, limit: f64) -> Result<L<'_>> {
    or(short(v, limit)?, null(v)?)
}
fn number_null(v: L<'_>) -> Result<L<'_>> {
    or(num(v, v.explicit_number()?)?, null(v)?)
}
fn execution<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(s, || {
        let host = dep(s, c"getWorkHost", &[])?;
        let scheduler = dep(s, c"getScheduler", &[])?;
        let r = record(s, a[0])?;
        if !host.truthy()? || !scheduler.truthy()? || !r.truthy()? {
            return fields(
                s,
                &[
                    ("busy", flag(s, true)?),
                    ("status", text(s, "unavailable")?),
                ],
            );
        }
        let c = fields(s, &[("s", s), ("host", host), ("record", r), ("id", a[0])])?;
        then(call(scheduler, c"status", &[a[0]])?, c, |c, a| {
            c.set(c"state", a[0])?;
            then(
                read_pending(c.get(c"s")?, c.get(c"id")?)?,
                c,
                execution_ready,
            )
        })
    })
}
fn execution_ready<'a>(c: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let s = c.get(c"s")?;
    let id = c.get(c"id")?;
    let st = c.get(c"state")?;
    let r = c.get(c"record")?;
    let p = a[0];
    let host = c.get(c"host")?;
    let ts = or(r.get(c"taskState")?, fields(s, &[])?)?;
    let ch = array(s)?;
    let raw = ts.get(c"classifyHistory")?;
    if raw.is_array()? {
        for item in rows(call(raw, c"slice", &[num(s, -20.)?])?)? {
            let row = fields(
                s,
                &[
                    ("at", number_null(item.optional(c"at")?)?),
                    ("taskId", short_null(item.optional(c"taskId")?, 160.)?),
                    ("goal", short(item.optional(c"goal")?, 500.)?),
                    ("phase", short(item.optional(c"phase")?, 80.)?),
                    ("state", short_null(item.optional(c"state")?, 8.)?),
                    ("error", flag(s, item.optional(c"error")?.is_true()?)?),
                    ("evidence", short_null(item.optional(c"evidence")?, 240.)?),
                ],
            )?;
            call(ch, c"push", &[row])?;
        }
    }
    let events = s
        .catch(|| {
            let recent = opt(s.get(c"deps")?, c"recentEvents", &[r.get(c"dirId")?])?;
            let out = array(s)?;
            if recent.is_array()? {
                let mut found = vec![];
                for e in rows(recent)? {
                    if e.optional(c"sessionId")?.equals(id)? {
                        found.push(e)
                    }
                }
                for e in found
                    .into_iter()
                    .rev()
                    .take(30)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                {
                    call(
                        out,
                        c"push",
                        &[fields(
                            s,
                            &[
                                ("ts", number_null(e.optional(c"ts")?)?),
                                (
                                    "type",
                                    or(short(e.optional(c"type")?, 80.)?, text(s, "event")?)?,
                                ),
                                ("detail", short(e.optional(c"detail")?, 500.)?),
                            ],
                        )?],
                    )?;
                }
            }
            Ok(out)
        })?
        .unwrap_or(array(s)?);
    let busy = st.get(c"active")?.truthy()?
        || st.get(c"queued")?.optional(c"length")?.truthy()?
        || (p.truthy()? && !p.get(c"resolved")?.truthy()?)
        || (!st.get(c"state")?.is_string("idle")? && !st.get(c"state")?.is_string("assessing")?)
        || call(host, c"isRunActive", &[id])?.truthy()?;
    let active = st.get(c"active")?;
    let pa = if active.truthy()? {
        let out = fields(s, &[])?;
        for k in [
            c"entryId",
            c"taskId",
            c"source",
            c"workKind",
            c"admittedAt",
            c"claimedAt",
            c"startedAt",
            c"attempt",
        ] {
            let v = active.get(k)?;
            if !v.nullish()? {
                out.set(
                    k,
                    if [c"admittedAt", c"claimedAt", c"startedAt", c"attempt"].contains(&k) {
                        num(s, v.explicit_number()?)?
                    } else {
                        short(v, 160.)?
                    },
                )?;
            }
        }
        out
    } else {
        null(s)?
    };
    let queued = array(s)?;
    let raw = st.get(c"queued")?;
    if raw.is_array()? {
        for i in rows(raw)? {
            let row = fields(
                s,
                &[
                    ("entryId", short(i.optional(c"entryId")?, 160.)?),
                    ("taskId", short_null(i.optional(c"taskId")?, 160.)?),
                    ("source", short_null(i.optional(c"source")?, 80.)?),
                    ("workKind", short_null(i.optional(c"workKind")?, 80.)?),
                    ("state", short_null(i.optional(c"state")?, 40.)?),
                    ("position", number_null(i.optional(c"position")?)?),
                    ("priority", flag(s, i.optional(c"priority")?.is_true()?)?),
                    ("admittedAt", number_null(i.optional(c"admittedAt")?)?),
                    ("text", short(i.optional(c"text")?, 32000.)?),
                ],
            )?;
            call(queued, c"push", &[row])?;
        }
    }
    fields(
        s,
        &[
            ("busy", flag(s, busy)?),
            ("status", call(host, c"getRunState", &[id])?),
            (
                "completed",
                flag(
                    s,
                    !busy
                        && port(s, c"isTerminalLetter", &[st.get(c"classifyState")?])?.truthy()?,
                )?,
            ),
            ("turnId", turn(s, id, p)?),
            (
                "pending",
                if p.truthy()? && !p.get(c"resolved")?.truthy()? {
                    p
                } else {
                    null(s)?
                },
            ),
            (
                "queue",
                fields(
                    s,
                    &[
                        (
                            "state",
                            or(short(st.get(c"state")?, 40.)?, text(s, "idle")?)?,
                        ),
                        ("freezeReason", short_null(st.get(c"freezeReason")?, 160.)?),
                        ("classifyState", short_null(st.get(c"classifyState")?, 8.)?),
                        ("active", pa),
                        ("queued", queued),
                        ("updatedAt", number_null(st.get(c"updatedAt")?)?),
                    ],
                )?,
            ),
            (
                "classify",
                fields(
                    s,
                    &[
                        (
                            "state",
                            short_null(
                                or(ts.get(c"classifyState")?, st.get(c"classifyState")?)?,
                                8.,
                            )?,
                        ),
                        ("goal", short(ts.get(c"goal")?, 500.)?),
                        ("phase", short(ts.get(c"phase")?, 80.)?),
                        ("goalState", short_null(ts.get(c"goalState")?, 16.)?),
                        ("apiError", or(ts.get(c"apiError")?, null(s)?)?),
                        ("cancelledAt", number_null(ts.get(c"cancelledAt")?)?),
                        ("updatedAt", number_null(ts.get(c"classifyUpdatedAt")?)?),
                        ("history", ch),
                    ],
                )?,
            ),
            ("events", events),
        ],
    )
}
fn discard<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(s, || {
        let r = record(s, a[0])?;
        let opts = default_object(a[1])?;
        for (condition, code) in [(
            !r.truthy()?
                || !r
                    .optional(c"taskBoundTaskId")?
                    .equals(opts.get(c"taskId")?)?,
            "not_created_here",
        )] {
            if condition {
                return fields(s, &[("ok", flag(s, false)?), ("code", text(s, code)?)]);
            }
        }
        let h = opt(s.get(c"deps")?, c"loadHistory", &[a[0]])?;
        if h.truthy()? && h.get(c"length")?.truthy()? {
            return fields(
                s,
                &[("ok", flag(s, false)?), ("code", text(s, "has_history")?)],
            );
        }
        let d = call(
            s.get(c"deps")?.get(c"directories")?,
            c"get",
            &[r.get(c"dirId")?],
        )?;
        let c = fields(s, &[("s", s), ("id", a[0])])?;
        if r.get(c"worktreePath")?.truthy()? && r.get(c"branch")?.truthy()? && d.truthy()? {
            return then(
                port(
                    s,
                    c"rollback",
                    &[
                        d.get(c"path")?,
                        r.get(c"worktreePath")?,
                        r.get(c"branch")?,
                        fields(s, &[("sessionId", a[0])])?,
                    ],
                )?,
                c,
                discard_done,
            );
        }
        discard_done(c, &mut [])
    })
}
fn discard_done<'a>(c: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let s = c.get(c"s")?;
    dep(
        s,
        c"persistRecords",
        &[
            text(s, "task-shell.independent-cancel")?,
            function(c, "deleteRecord", 1, 1, |c, a| {
                call(a[0], c"delete", &[c.get(c"id")?])
            })?,
        ],
    )?;
    opt(s.get(c"deps")?, c"resetChatState", &[c.get(c"id")?])?;
    fields(s, &[("ok", flag(s, true)?)])
}
// Creation inherits the session factory's defaults, including auto-commit.
fn create_execution<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(s, || {
        let t = a[0];
        let d = call(
            s.get(c"deps")?.get(c"directories")?,
            c"get",
            &[t.get(c"dirId")?],
        )?;
        if !d.truthy()? {
            return Err(fail(s, "directory_missing"));
        }
        let owner = call(s.get(c"runtime")?, c"ownerOf", &[t])?;
        let input = spread(a[1])?;
        if t.get(c"assigneeEmployeeId")?.truthy()? {
            input.set(c"assigneeEmployeeId", t.get(c"assigneeEmployeeId")?)?;
            input.set(
                c"assigneeSnapshot",
                or(t.get(c"assigneeSnapshot")?, null(s)?)?,
            )?;
        }
        input.spread_from(fields(
            s,
            &[
                ("dir", d),
                ("id", t.get(c"sessionId")?),
                ("kind", text(s, "chat")?),
                ("label", t.get(c"title")?),
                ("taskBoundTaskId", t.get(c"id")?),
                (
                    "workspaceOwnerSessionId",
                    if owner.truthy()?
                        && !owner.get(c"standalone")?.truthy()?
                        && !t.get(c"taskFirst")?.truthy()?
                    {
                        owner.get(c"sourceSessionId")?
                    } else {
                        null(s)?
                    },
                ),
                (
                    "workspaceBaseCommit",
                    or(t.get(c"forkBaseline")?.optional(c"commit")?, null(s)?)?,
                ),
                ("persistence", text(s, "required")?),
                ("persistenceSource", text(s, "task-shell.create")?),
            ],
        )?)?;
        let c = fields(s, &[("s", s), ("task", t), ("dir", d)])?;
        then(dep(s, c"createSessionRecord", &[input])?, c, |c, a| {
            if !a[0].get(c"ok")?.truthy()? {
                return Ok(a[0]);
            }
            let s = c.get(c"s")?;
            let t = c.get(c"task")?;
            let r = record(s, t.get(c"sessionId")?)?;
            if !r.get(c"taskBoundTaskId")?.equals(t.get(c"id")?)?
                || !r.get(c"dirId")?.equals(t.get(c"dirId")?)?
            {
                return Err(fail(s, "execution_identity_conflict"));
            }
            if r.get(c"workspaceState")?.is_string("planned")? {
                return fields(s, &[("ok", flag(s, true)?), ("baseline", null(s)?)]);
            }
            c.set(c"record", r)?;
            then(
                port(
                    s,
                    c"execFile",
                    &[
                        text(s, "git")?,
                        s.from_value(&V::Array(vec![V::from("rev-parse"), V::from("HEAD")]))?,
                        fields(
                            s,
                            &[
                                ("cwd", r.get(c"worktreePath")?),
                                ("timeout", num(s, 15000.)?),
                            ],
                        )?,
                    ],
                )?,
                c,
                |c, a| {
                    let r = c.get(c"record")?;
                    fields(
                        c,
                        &[
                            ("ok", flag(c, true)?),
                            (
                                "baseline",
                                fields(
                                    c,
                                    &[
                                        ("commit", call(a[0].get(c"stdout")?, c"trim", &[])?),
                                        ("branch", r.get(c"branch")?),
                                        ("baseBranch", c.get(c"dir")?.get(c"baseBranch")?),
                                        ("worktreePath", r.get(c"worktreePath")?),
                                    ],
                                )?,
                            ),
                        ],
                    )
                },
            )
        })
    })
}
fn operations(s: L<'_>) -> Result<L<'_>> {
    if s.get(c"operations")?.truthy()? {
        return s.get(c"operations");
    }
    runtime(s)?;
    let p = methods(
        s,
        &[
            ("revisionOf", 1, |s, a| {
                index(s, &mut [a[0].get(c"shellId")?, undef(s)?])?.get(c"scopeRevision")
            }),
            ("readCurrentTurn", 1, |s, a| {
                async_result(s, || {
                    then(
                        read_pending(s, a[0])?,
                        fields(s, &[("s", s), ("id", a[0])])?,
                        |c, a| {
                            turn(
                                c.get(c"s")?,
                                c.get(c"id")?,
                                if a[0].nullish()? { null(c)? } else { a[0] },
                            )
                        },
                    )
                })
            }),
            ("resolveTarget", 2, |s, a| {
                async_result(s, || {
                    let t = get(s, "task", a[1])?;
                    if !t.truthy()? {
                        let e = error_value(s, "task_not_found")?;
                        e.set(c"code", text(s, "task_not_found")?)?;
                        e.set(c"status", num(s, 404.)?)?;
                        return Err(e.throw_error());
                    }
                    let link = text(
                        s,
                        &format!(
                            "{}:{}",
                            fold_string(a[0].get(c"shellId")?)?,
                            fold_string(a[1])?
                        ),
                    )?;
                    if !get(s, "link", link)?.truthy()? {
                        let e = error_value(s, "task_not_linked")?;
                        e.set(c"code", text(s, "task_not_linked")?)?;
                        e.set(c"status", num(s, 403.)?)?;
                        return Err(e.throw_error());
                    }
                    opt(runtime(s)?, c"assertBoardWritable", &[a[1]])?;
                    Ok(t)
                })
            }),
            ("effectiveTaskOf", 2, |s, a| {
                let h = or(history(s)?.call_plain(&[a[0]])?, array(s)?)?;
                for m in rows(h)? {
                    if m.optional(c"turnId")?.equals(a[1])? {
                        let v = call(s.get(c"operations")?.get(c"overlay")?, c"get", a)?
                            .optional(c"taskId")?;
                        return if !v.nullish()? {
                            Ok(v)
                        } else {
                            let t = m.get(c"taskId")?;
                            if t.nullish()? {
                                null(s)
                            } else {
                                Ok(t)
                            }
                        };
                    }
                }
                null(s)
            }),
            ("taskTitle", 1, |s, a| {
                or(get(s, "task", a[0])?.optional(c"title")?, null(s)?)
            }),
            ("scopeOf", 1, |s, a| call(runtime(s)?, c"chatScope", a)),
            ("notify", 2, |s, a| {
                opt(s.get(c"deps")?, c"onAttributionChanged", a)
            }),
            ("turnOrderOf", 1, |s, a| {
                let out = array(s)?;
                for m in rows(history(s)?.call_plain(a)?)? {
                    let id = m.optional(c"turnId")?;
                    if id.truthy()? {
                        call(out, c"push", &[id])?;
                    }
                }
                Ok(out)
            }),
        ],
    )?;
    p.set(c"store", store(s)?)?;
    let v = port(s, c"createOperations", &[p])?;
    s.set(c"operations", v)?;
    Ok(v)
}
fn decisions(s: L<'_>) -> Result<L<'_>> {
    if s.get(c"decisions")?.truthy()? {
        return s.get(c"decisions");
    }
    let st = store(s)?;
    let ops = operations(s)?;
    let p = methods(
        s,
        &[
            ("scopeOf", 1, |s, a| call(runtime(s)?, c"chatScope", a)),
            ("settleAttribution", 3, |s, a| {
                call(runtime(s)?, c"settleAttribution", a)
            }),
            ("restoreSettledCursor", 2, |s, a| {
                call(runtime(s)?, c"restoreSettledCursor", a)
            }),
            ("isTurnBusy", 2, |s, a| {
                let p = pending(s, a[0])?;
                flag(
                    s,
                    (p.truthy()?
                        && !p.get(c"resolved")?.is_true()?
                        && p.get(c"turnId")?.equals(a[1])?)
                        || turn(s, a[0], pending(s, a[0])?)?.equals(a[1])?,
                )
            }),
            ("taskTitle", 1, |s, a| {
                or(get(s, "task", a[0])?.optional(c"title")?, null(s)?)
            }),
            ("onAttributionChanged", 2, |s, a| {
                opt(s.get(c"deps")?, c"onAttributionChanged", a)
            }),
        ],
    )?;
    p.set(c"store", st)?;
    p.set(c"operations", ops)?;
    let v = port(s, c"createDecisions", &[p])?;
    s.set(c"decisions", v)?;
    Ok(v)
}
fn index<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let rt = runtime(s)?;
    let scope = call(rt, c"chatScope", &[a[0]])?;
    let tasks = array(s)?;
    for t in rows(call(rt, c"listTasks", &[])?)? {
        if call(
            scope.get(c"sessionIds")?,
            c"includes",
            &[t.get(c"sessionId")?],
        )?
        .truthy()?
        {
            call(tasks, c"push", &[t])?;
        }
    }
    let shell = or(get(s, "shell", a[0])?, fields(s, &[])?)?;
    let target = or(
        shell.get(c"currentTaskId")?,
        or(shell.get(c"defaultTaskId")?, null(s)?)?,
    )?;
    let p = fields(
        s,
        &[
            ("tasks", tasks),
            ("codeFor", s.get(c"deps")?.get(c"taskShortCode")?),
            (
                "isTarget",
                function(target, "isTarget", 1, 1, |t, a| flag(t, t.equals(a[0])?))?,
            ),
            (
                "cursorVersion",
                or(shell.get(c"cursorVersion")?, num(s, 0.)?)?,
            ),
            (
                "includeEmpty",
                flag(s, default_object(a[1])?.get(c"includeEmpty")?.is_true()?)?,
            ),
            ("overlay", operations(s)?.get(c"overlay")?.get(c"apply")?),
            (
                "capabilitiesOf",
                function(rt, "capabilitiesOf", 1, 1, |rt, a| {
                    let access = or(call(rt, c"taskAccess", &[a[0]])?, fields(rt, &[])?)?;
                    let w = !access.get(c"readOnly")?.is_true()?
                        && !a[0].optional(c"ready")?.is_false()?;
                    fields(
                        rt,
                        &[
                            ("canDetach", flag(rt, w)?),
                            ("canSelectTarget", flag(rt, w)?),
                        ],
                    )
                })?,
            ),
        ],
    )?;
    port(
        s,
        c"collectIndex",
        &[scope, history(s)?, s.get(c"deps")?.get(c"getChatState")?, p],
    )
}
fn send_session<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(s, || {
        let shell = open(s, &mut [a[0]])?;
        runtime(s)?;
        let opts = default_object(a[2])?;
        let client = opts.get(c"clientMsgId")?;
        let p = fields(
            s,
            &[
                ("text", a[1]),
                (
                    "clientMsgId",
                    if client.truthy()? {
                        client
                    } else {
                        port(s, c"uuid", &[])?
                    },
                ),
                ("intent", text(s, "work")?),
            ],
        )?;
        for k in [c"unattended", c"lang"] {
            let v = opts.get(k)?;
            if v.truthy()? {
                p.set(k, v)?;
            }
        }
        if opts.get(c"voice")?.truthy()? {
            p.set(c"inputSource", text(s, "voice")?)?;
            p.set(c"voiceRaw", opts.get(c"voice")?.get(c"raw")?)?;
        }
        let c = fields(
            s,
            &[
                ("s", s),
                ("shell", shell),
                ("options", opts),
                ("payload", p),
                ("text", a[1]),
            ],
        )?;
        if opts.get(c"userInputRequestId")?.truthy()? {
            return then(
                call(
                    runtime(s)?,
                    c"detail",
                    &[shell.get(c"id")?, shell.get(c"currentTaskId")?],
                )?,
                c,
                |c, a| {
                    let p = c.get(c"payload")?;
                    p.set(c"taskId", c.get(c"shell")?.get(c"currentTaskId")?)?;
                    p.set(c"intent", text(c, "answer")?)?;
                    p.set(c"requestId", c.get(c"options")?.get(c"userInputRequestId")?)?;
                    p.set(c"turnId", a[0].get(c"execution")?.get(c"turnId")?)?;
                    send_session_ready(c, &mut [])
                },
            );
        }
        send_session_ready(c, &mut [])
    })
}
fn send_session_ready<'a>(c: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let s = c.get(c"s")?;
    let o = c.get(c"options")?;
    let p = c.get(c"payload")?;
    let sh = c.get(c"shell")?;
    let job = if o.get(c"taskId")?.truthy()? && !o.get(c"userInputRequestId")?.truthy()? {
        call(
            runtime(s)?,
            c"sendExplicit",
            &[
                sh.get(c"id")?,
                p,
                fields(
                    s,
                    &[
                        ("taskId", o.get(c"taskId")?),
                        ("taskStart", flag(s, o.get(c"taskStart")?.is_true()?)?),
                        ("taskSource", o.get(c"taskSource")?),
                        ("taskText", or(o.get(c"taskText")?, c.get(c"text")?)?),
                    ],
                )?,
            ],
        )?
    } else {
        let opts = fields(s, &[])?;
        if o.get(c"unattendedSystem")?.is_true()? && p.get(c"intent")?.is_string("answer")? {
            opts.set(c"supervisorAnswer", flag(s, true)?)?;
        }
        call(runtime(s)?, c"send", &[sh.get(c"id")?, p, opts])?
    };
    then(job, c, |c, a| {
        let r = spread(a[0])?;
        let sh = c.get(c"shell")?;
        r.set(c"chatId", a[0].get(c"sessionId")?)?;
        r.set(c"targetSessionId", a[0].get(c"sessionId")?)?;
        r.set(c"shellId", sh.get(c"id")?)?;
        let enc = c.global()?.get(c"encodeURIComponent")?;
        let mut url = format!(
            "/air?task={}",
            fold_string(enc.call_plain(&[a[0].get(c"taskId")?])?)?
        );
        if sh.get(c"dirId")?.truthy()? {
            url.push_str(&format!(
                "&dir={}",
                fold_string(enc.call_plain(&[sh.get(c"dirId")?])?)?
            ));
        }
        r.set(c"url", text(c, &url)?)?;
        Ok(r)
    })
}
fn send_client<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(s, || {
        let rt = runtime(s)?;
        if a[2].truthy()? {
            call(rt, c"chatScope", &[a[2], a[0]])?;
        }
        let sh = if a[2].truthy()? {
            call(rt, c"view", &[a[2]])?
        } else {
            open(s, &mut [a[0]])?
        };
        let c = fields(
            s,
            &[("rt", rt), ("id", a[0]), ("shell", sh), ("message", a[1])],
        )?;
        let target = function(c, "target", 0, 0, |c, _| {
            or(
                call(c.get(c"rt")?, c"owns", &[c.get(c"id")?])?.optional(c"id")?,
                c.get(c"shell")?.get(c"currentTaskId")?,
            )
        })?;
        then(
            call(rt, c"sendChatInput", &[sh.get(c"id")?, a[1], target])?,
            c,
            |c, a| {
                let r = spread(a[0])?;
                r.set(c"shellId", c.get(c"shell")?.get(c"id")?)?;
                r.set(c"clientMsgId", c.get(c"message")?.get(c"clientMsgId")?)?;
                Ok(r)
            },
        )
    })
}
fn send_task<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(s, || {
        let rt = runtime(s)?;
        let c = fields(
            s,
            &[
                ("s", s),
                ("id", a[0]),
                ("text", a[1]),
                ("options", default_object(a[2])?),
            ],
        )?;
        then(call(rt, c"bindPlannedTask", &[a[0]])?, c, |c, a| {
            let s = c.get(c"s")?;
            let e = a[0];
            let o = c.get(c"options")?;
            for (condition, code, message) in [
                (
                    e.get(c"readOnly")?.truthy()?,
                    "task_read_only",
                    "The fixed Air task is archived or read-only",
                ),
                (
                    !e.get(c"ownerShellId")?.truthy()?,
                    "task_owner_missing",
                    "The fixed Air task has no owning task shell",
                ),
            ] {
                if condition {
                    return Err(port(
                        s,
                        c"failure",
                        &[text(s, code)?, text(s, message)?, num(s, 409.)?],
                    )?
                    .throw_error());
                }
            }
            let client = o.get(c"clientMsgId")?;
            call(
                runtime(s)?,
                c"sendExplicit",
                &[
                    e.get(c"ownerShellId")?,
                    fields(
                        s,
                        &[
                            ("text", string(or(c.get(c"text")?, text(s, "")?)?)?),
                            (
                                "clientMsgId",
                                if client.truthy()? {
                                    client
                                } else {
                                    port(s, c"uuid", &[])?
                                },
                            ),
                            ("intent", text(s, "work")?),
                        ],
                    )?,
                    fields(
                        s,
                        &[
                            ("taskId", c.get(c"id")?),
                            ("taskStart", flag(s, false)?),
                            ("taskSource", or(o.get(c"source")?, text(s, "task-shell")?)?),
                            (
                                "taskText",
                                or(o.get(c"taskText")?, e.get(c"task")?.get(c"title")?)?,
                            ),
                        ],
                    )?,
                ],
            )
        })
    })
}
fn summary<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let rt = runtime(s)?;
    let st = store(s)?;
    let mut t = if st.get(c"cachedById")?.nullish()? {
        undef(s)?
    } else {
        call(
            call(st, c"cachedById", &[text(s, "task")?])?,
            c"get",
            &[a[0]],
        )?
    };
    if t.nullish()? {
        for v in rows(call(rt, c"listTasks", &[])?)? {
            if v.get(c"id")?.equals(a[0])? {
                t = v;
                break;
            }
        }
    }
    if !t.truthy()? {
        return null(s);
    }
    let lifecycle = or(key(board(s)?.optional(c"tasks")?, a[0])?, t)?;
    let rec = record(s, t.get(c"sessionId")?)?;
    let access = call(rt, c"taskAccess", &[t])?;
    let source = spread(t.get(c"runtime")?)?;
    source.spread_from(rec)?;
    let run = fields(s, &[])?;
    for k in [
        c"cli",
        c"model",
        c"provider",
        c"providerSelection",
        c"effort",
        c"claudeWorkflow",
        c"preferSubtasks",
        c"agent",
    ] {
        let v = source.get(k)?;
        if !v.undefined()? {
            run.set(k, v)?;
        }
    }
    fields(
        s,
        &[
            ("id", a[0]),
            ("dirId", t.get(c"dirId")?),
            ("title", or(lifecycle.get(c"title")?, t.get(c"title")?)?),
            (
                "status",
                or(lifecycle.get(c"status")?, access.get(c"status")?)?,
            ),
            ("readOnly", access.get(c"readOnly")?),
            ("sessionId", t.get(c"sessionId")?),
            ("runtime", run),
        ],
    )
}
const HOST_PATH: &str = "/api/__host/task-shell";
fn mount<'a>(ports: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let app = a[0];
    let opts = default_object(a[1])?;
    if !app.truthy()? || !callable(app.get(c"post")?)? {
        return Err(ports.type_error("[task-shell-host] Express-compatible app is required"));
    }
    if !callable(opts.get(c"getRuntime")?)? {
        return Err(ports.type_error("[task-shell-host] dependency missing: getRuntime"));
    }
    let s = fields(
        ports,
        &[
            ("ports", ports),
            ("options", opts),
            ("local", or(opts.get(c"isLocal")?, ports.get(c"isLocal")?)?),
        ],
    )?;
    call(
        app,
        c"post",
        &[
            text(ports, HOST_PATH)?,
            function(s, "taskShellHost", 2, 2, |s, a| {
                if !s.get(c"local")?.call_plain(&[a[0]])?.truthy()? {
                    return error(a[1], 404, "not found", false);
                }
                let b = a[0].get(c"body")?;
                let body = if b.truthy()? && object(b)? && !b.is_array()? {
                    b
                } else {
                    fields(s, &[])?
                };
                let c = fields(s, &[("s", s), ("body", body), ("res", a[1])])?;
                // Preserve Promise.resolve().then(...): operation starts after the handler returns.
                let job = then(undef(s)?, c, |c, _| {
                    let result = crate::task_shell_host::dispatch(
                        c.get(c"s")?.get(c"options")?,
                        c.get(c"body")?,
                        0,
                        null(c)?,
                    )?;
                    if result.get(c"taskMessage")?.truthy()? {
                        then(result.get(c"value")?, c, |c, _| {
                            let r = crate::task_shell_host::dispatch(
                                c.get(c"s")?.get(c"options")?,
                                c.get(c"body")?,
                                1,
                                null(c)?,
                            )?;
                            then(r.get(c"value")?, c, |c, a| {
                                let r = crate::task_shell_host::dispatch(
                                    c.get(c"s")?.get(c"options")?,
                                    c.get(c"body")?,
                                    2,
                                    a[0],
                                )?;
                                route_result(c, r)
                            })
                        })
                    } else {
                        route_result(c, result)
                    }
                })?;
                recover(job, c, |c, a| {
                    let e = a[0];
                    let detail = call(c.get(c"s")?.get(c"ports")?, c"cleanError", &[e])?;
                    let out = pick(detail, &[c"code", c"message"])?;
                    if !e.optional(c"status")?.undefined()? {
                        out.set(c"status", e.get(c"status")?)?;
                    }
                    if e.optional(c"conflicts")?.is_array()? {
                        out.set(c"conflicts", e.get(c"conflicts")?)?;
                    }
                    let d = e.optional(c"detail")?;
                    if d.truthy()? && object(d)? {
                        out.set(c"detail", d)?;
                    }
                    if e.optional(c"receiptId")?.truthy()? {
                        out.set(c"receiptId", e.get(c"receiptId")?)?;
                        out.set(c"taskId", e.get(c"taskId")?)?;
                        out.set(
                            c"notDelivered",
                            flag(c, e.get(c"notDelivered")?.is_true()?)?,
                        )?;
                    }
                    send(
                        c.get(c"res")?,
                        None,
                        fields(c, &[("ok", flag(c, false)?), ("error", out)])?,
                    )
                })
            })?,
        ],
    )?;
    undef(ports)
}
fn route_result<'a>(c: L<'a>, r: L<'a>) -> Result<L<'a>> {
    if !r.get(c"known")?.truthy()? {
        return error(c.get(c"res")?, 400, "unknown host operation", false);
    }
    then(r.get(c"value")?, c, |c, a| {
        send(
            c.get(c"res")?,
            None,
            fields(
                c,
                &[
                    ("ok", flag(c, true)?),
                    ("value", if a[0].undefined()? { null(c)? } else { a[0] }),
                ],
            )?,
        )
    })
}
fn page<'a>(s: L<'a>, scope: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let o = spread(options)?;
    o.set(c"overlay", operations(s)?.get(c"overlay")?.get(c"apply")?)?;
    port(
        s,
        c"historyPage",
        &[scope, history(s)?, s.get(c"deps")?.get(c"getChatState")?, o],
    )
}
fn sweep<'a>(s: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let job = || call(operations(s)?, c"expireOlderThan", &[]);
    if let Err(e) = job() {
        let cause = s.exception_value()?;
        let msg = match cause {
            Some(e) => e.get(c"message")?,
            None => text(s, &e.reason)?,
        };
        call(
            s.global()?.get(c"console")?,
            c"warn",
            &[text(s, "[task-attribution] sweep failed")?, msg],
        )?;
    }
    undef(s)
}
fn mount_routes<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let opts = methods(
        s,
        &[
            ("getRuntime", 0, |s, _| runtime(s)),
            ("open", 1, open),
            ("taskEntry", 2, |s, a| {
                call(runtime(s)?, c"bindPlannedTask", a)
            }),
            ("taskIndex", 2, index),
            ("taskOperations", 0, |s, _| operations(s)),
            ("attributionDecisions", 0, |s, _| decisions(s)),
            ("relations", 0, |s, _| runtime(s)?.get(c"relations")),
            ("independent", 0, |s, _| runtime(s)?.get(c"independent")),
            ("history", 2, |s, a| {
                page(s, call(runtime(s)?, c"chatScope", &[a[0]])?, a[1])
            }),
        ],
    )?;
    let collect = function(s, "artifacts", 1, 1, |s, a| {
        async_result(s, || {
            then(call(runtime(s)?, c"taskEntry", &[a[0]])?, s, |s, a| {
                port(
                    s,
                    c"collectArtifacts",
                    &[
                        a[0],
                        port(s, c"listDocs", &[])?,
                        s.get(c"ports")?.get(c"artifactFileExists")?,
                    ],
                )
            })
        })
    })?;
    opts.set(c"artifacts", port(s, c"createArtifactsMemo", &[collect])?)?;
    mount(s.get(c"ports")?, &mut [a[0], opts])?;
    call(runtime(s)?.get(c"independent")?, c"start", &[])?;
    let heal = function(s, "heal", 0, 0, |s, _| {
        s.set(c"healTimer", null(s)?)?;
        // Evaluation of heal precedes Promise.resolve, just as in the old timer.
        recover(
            resolved(call(runtime(s)?.get(c"separation")?, c"heal", &[])?)?,
            s,
            |s, a| {
                call(
                    s.global()?.get(c"console")?,
                    c"warn",
                    &[
                        text(s, "[task-separation] heal failed")?,
                        a[0].get(c"message")?,
                    ],
                )
            },
        )?;
        undef(s)
    })?;
    let timer = port(s, c"setTimeout", &[heal, num(s, 1000.)?])?;
    s.set(c"healTimer", timer)?;
    if callable(timer.get(c"unref")?)? {
        call(timer, c"unref", &[])?;
    }
    call(
        decisions(s)?,
        c"start",
        &[s.get(c"deps")?.get(c"attributionQueueIntervalMs")?],
    )?;
    call(
        operations(s)?,
        c"start",
        &[s.get(c"deps")?.get(c"attributionQueueIntervalMs")?],
    )?;
    sweep(s, &mut [])?;
    if !s.get(c"sweepTimer")?.truthy()? {
        let timer = port(
            s,
            c"setInterval",
            &[function(s, "sweep", 0, 0, sweep)?, num(s, 86400000.)?],
        )?;
        s.set(c"sweepTimer", timer)?;
        if callable(timer.get(c"unref")?)? {
            call(timer, c"unref", &[])?;
        }
    }
    undef(s)
}
fn guard<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let o = default_object(a[2])?;
    let b = board(s)?;
    for id in [
        o.get(c"taskId")?,
        record(s, a[0])?.optional(c"taskBoundTaskId")?,
    ] {
        if !id.truthy()? {
            continue;
        }
        let task = if b.truthy()? {
            port(s, c"resolveTask", &[b, id])?
        } else {
            b
        };
        let code = if opt(b.optional(c"deletedTaskIds")?, c"includes", &[id])?.truthy()? {
            Some("task_deleted")
        } else if task.optional(c"deleting")?.truthy()? {
            Some("task_deleting")
        } else if task.optional(c"status")?.is_string("archived")? {
            Some("task_archived")
        } else if opt(
            opt(s.get(c"deps")?, c"getTaskBoard", &[])?,
            c"isTaskLifecycleBusy",
            &[id],
        )?
        .truthy()?
        {
            Some("task_busy")
        } else {
            None
        };
        if let Some(code) = code {
            return fields(s, &[("ok", flag(s, false)?), ("code", text(s, code)?)]);
        }
    }
    if !owns(s, a[0])?.truthy()? {
        return null(s);
    }
    let rt = runtime(s)?;
    if call(rt, c"owns", &[a[0]])?.truthy()? {
        call(rt, c"guardAdmission", &[a[0], a[1], o])
    } else {
        fields(
            s,
            &[
                ("ok", flag(s, false)?),
                ("code", text(s, "task_shell_state_unavailable")?),
            ],
        )
    }
}
fn update_receipt_text<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    if !owns(s, a[0])?.truthy()? || !a[1].truthy()? {
        return fields(s, &[("ok", flag(s, true)?), ("updated", flag(s, false)?)]);
    }
    let rt = runtime(s)?;
    if call(rt, c"owns", &[a[0]])?.truthy()? {
        call(rt, c"updateReceiptText", &[a[0], a[1], a[2]])
    } else {
        fields(s, &[("ok", flag(s, true)?), ("updated", flag(s, false)?)])
    }
}
const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

fn fnv_bytes(hash: &mut u64, bytes: &[u8]) {
    for &b in bytes {
        *hash ^= u64::from(b);
        *hash = hash.wrapping_mul(FNV_PRIME);
    }
}
fn fnv_bool(hash: &mut u64, value: bool) {
    fnv_bytes(hash, &[if value { 1 } else { 0 }, 0xff]);
}
fn fnv_val(hash: &mut u64, value: L<'_>) -> Result<()> {
    match value.kind()? {
        sys::ValueType::napi_undefined => fnv_bytes(hash, &[0, 0xff]),
        sys::ValueType::napi_null => fnv_bytes(hash, &[1, 0xff]),
        sys::ValueType::napi_boolean => {
            fnv_bytes(hash, &[2, if value.is_true()? { 1 } else { 0 }, 0xff]);
        }
        sys::ValueType::napi_number => {
            fnv_bytes(hash, &[3]);
            fnv_bytes(hash, &value.number()?.to_le_bytes());
            fnv_bytes(hash, &[0xff]);
        }
        sys::ValueType::napi_string => {
            fnv_bytes(hash, &[4]);
            if let Some(js) = value.string()? {
                let bytes = js.utf8_lossy_bytes();
                fnv_bytes(hash, &(bytes.len() as u64).to_le_bytes());
                fnv_bytes(hash, &bytes);
            }
            fnv_bytes(hash, &[0xff]);
        }
        _ => {
            fnv_bytes(hash, &[5]);
            let s = fold_string(value)?;
            fnv_bytes(hash, &(s.len() as u64).to_le_bytes());
            fnv_bytes(hash, s.as_bytes());
            fnv_bytes(hash, &[0xff]);
        }
    }
    Ok(())
}
/// 计算 migrateTaskSessions 的完整失效签名：
/// 覆盖 store.epoch(['task','task-first:indexed'])、board revision + deletedTaskIds、
/// directories 集合、以及 records 中影响迁移/绑定的全部字段。
/// 任一依赖端口不具备可观测接口（例如测试 mock store 无 epoch）时返回 None（不短路）。
fn migration_signature(s: L<'_>) -> Result<Option<String>> {
    let st = store(s)?;
    if !callable(st.get(c"epoch")?)? {
        return Ok(None);
    }
    let kinds = array(s)?;
    call(
        kinds,
        c"push",
        &[text(s, "task")?, text(s, "task-first:indexed")?],
    )?;
    let store_epoch = fold_string(call(st, c"epoch", &[kinds])?)?;

    let mut board_hash = FNV_OFFSET;
    let mut deleted_count: u64 = 0;
    let b = board(s)?;
    if b.truthy()? && object(b)? {
        fnv_val(&mut board_hash, b.optional(c"revision")?)?;
        let deleted = b.optional(c"deletedTaskIds")?;
        if deleted.is_array()? {
            deleted.for_each(|id| {
                deleted_count += 1;
                fnv_val(&mut board_hash, id)
            })?;
        } else if !deleted.nullish()? {
            return Ok(None);
        }
    }

    let mut dir_hash = FNV_OFFSET;
    let mut dir_count: u64 = 0;
    let dirs = s.get(c"deps")?.get(c"directories")?;
    if dirs.truthy()? {
        if !callable(dirs.get(c"entries")?)? {
            return Ok(None);
        }
        call(dirs, c"entries", &[])?.for_each(|entry| {
            dir_count += 1;
            fnv_val(&mut dir_hash, entry.element(0)?)?;
            fnv_bool(&mut dir_hash, entry.element(1)?.truthy()?);
            Ok(())
        })?;
    }

    let records = s.get(c"deps")?.get(c"records")?;
    if !records.truthy()? || !callable(records.get(c"values")?)? {
        return Ok(None);
    }
    let mut rec_hash = FNV_OFFSET;
    let mut rec_count: u64 = 0;
    call(records, c"values", &[])?.for_each(|r| {
        rec_count += 1;
        if r.truthy()? && object(r)? {
            fnv_val(&mut rec_hash, r.optional(c"id")?)?;
            fnv_val(&mut rec_hash, r.optional(c"kind")?)?;
            fnv_val(&mut rec_hash, r.optional(c"type")?)?;
            fnv_val(&mut rec_hash, r.optional(c"dirId")?)?;
            fnv_val(&mut rec_hash, r.optional(c"taskBoundTaskId")?)?;
            fnv_bool(&mut rec_hash, r.optional(c"taskExecutionSlot")?.truthy()?);
            fnv_bool(&mut rec_hash, r.optional(c"experimentalMode")?.truthy()?);
        } else {
            fnv_bytes(&mut rec_hash, &[0, 0xff]);
        }
        Ok(())
    })?;

    Ok(Some(format!(
        "{store_epoch}|{board_hash:016x}:{deleted_count}|{dir_hash:016x}:{dir_count}|{rec_hash:016x}:{rec_count}"
    )))
}
fn clone_migration_result(r: L<'_>) -> Result<L<'_>> {
    let migrated = call(r.get(c"migrated")?, c"slice", &[])?;
    let tasks = call(r.get(c"tasks")?, c"slice", &[])?;
    fields(
        r,
        &[
            ("ok", flag(r, true)?),
            ("migrated", migrated),
            ("errors", array(r)?),
            ("tasks", tasks),
        ],
    )
}
fn migrate<'a>(s: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(s, || {
        let rt = runtime(s)?;
        let before_sig = migration_signature(s)?;
        if let Some(ref sig) = before_sig {
            let memo = s.get(c"migrationMemo")?;
            if memo.truthy()? && memo.get(c"sig")?.is_string(sig)? {
                return clone_migration_result(memo.get(c"result")?);
            }
        }
        let rs = call(
            s.global()?.get(c"Array")?,
            c"from",
            &[call(s.get(c"deps")?.get(c"records")?, c"values", &[])?],
        )?;
        let before_val = match before_sig {
            Some(ref sig) => text(s, sig)?,
            None => null(s)?,
        };
        let frame = fields(s, &[("s", s), ("beforeSig", before_val)])?;
        then(call(rt, c"migrateTaskSessions", &[rs])?, frame, |f, a| {
            let s = f.get(c"s")?;
            let r = a[0];
            let ready = s.global()?.get(c"Set")?.construct(&[r.get(c"migrated")?])?;
            let ts = if r.get(c"tasks")?.is_array()? {
                r.get(c"tasks")?
            } else {
                call(runtime(s)?, c"listTasks", &[])?
            };
            let bindings = array(s)?;
            let records = s.get(c"deps")?.get(c"records")?;
            for t in rows(ts)? {
                if call(ready, c"has", &[t.get(c"id")?])?.truthy()?
                    && call(records, c"has", &[t.get(c"sessionId")?])?.truthy()?
                    && !record(s, t.get(c"sessionId")?)?
                        .get(c"taskBoundTaskId")?
                        .truthy()?
                {
                    call(bindings, c"push", &[t])?;
                }
            }
            if bindings.get(c"length")?.truthy()? {
                dep(
                    s,
                    c"persistRecords",
                    &[
                        text(s, "task-first.bind-executions")?,
                        function(bindings, "bindExecutions", 1, 1, |ts, a| {
                            for t in rows(ts)? {
                                let r = call(a[0], c"get", &[t.get(c"sessionId")?])?;
                                if r.truthy()? && !r.get(c"taskBoundTaskId")?.truthy()? {
                                    r.assign(c"taskBoundTaskId", t.get(c"id")?)?;
                                }
                            }
                            undef(ts)
                        })?,
                    ],
                )?;
            }
            // 仅在结果无错且本次异步迁移期间全局签名保持稳态（before == after）时
            // 才锁定短路缓存，既杜绝缓存失败态，也杜绝并发新增会话的竞态漏迁。
            let cacheable = r.truthy()?
                && object(r)?
                && r.get(c"ok")?.is_true()?
                && r.get(c"errors")?.is_array()?
                && r.get(c"errors")?.get(c"length")?.is_number(0.)?
                && r.get(c"migrated")?.is_array()?
                && r.get(c"tasks")?.is_array()?;
            let before = f.get(c"beforeSig")?;
            if cacheable && before.truthy()? {
                if let Some(after) = migration_signature(s)? {
                    if before.is_string(&after)? {
                        let stored = clone_migration_result(r)?;
                        s.set(
                            c"migrationMemo",
                            fields(s, &[("sig", text(s, &after)?), ("result", stored)])?,
                        )?;
                    } else {
                        s.set(c"migrationMemo", null(s)?)?;
                    }
                }
            } else {
                s.set(c"migrationMemo", null(s)?)?;
            }
            Ok(r)
        })
    })
}
fn create<'a>(ports: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let s = fields(ports, &[("ports", ports), ("deps", a[0])])?;
    s.set(c"workspace", port(s, c"createWorkspace", &[a[0]])?)?;
    s.set(c"settings", port(s, c"createSettings", &[])?)?;
    let out = defaulted_methods(
        s,
        &[
            ("mountRoutes", 1, 1, mount_routes),
            ("taskIndex", 1, 2, index),
            ("taskOperations", 0, 0, |s, _| operations(s)),
            ("attributionSettings", 0, 0, |s, _| s.get(c"settings")),
            ("attributionDecisions", 0, 0, |s, _| decisions(s)),
            ("chatHistory", 2, 2, |s, a| {
                page(
                    s,
                    call(
                        runtime(s)?,
                        c"chatScope",
                        &[a[0], a[1].get(c"activeSessionId")?],
                    )?,
                    a[1],
                )
            }),
            ("clearChatHistory", 3, 4, |s, a| {
                async_result(s, || {
                    let scope = call(runtime(s)?, c"chatScope", &[a[0], a[1]])?;
                    let reader = history(s)?;
                    let c = fields(
                        s,
                        &[
                            ("s", s),
                            ("scope", scope),
                            ("reader", reader),
                            ("active", a[1]),
                            ("options", default_object(a[3])?),
                        ],
                    )?;
                    let hide = function(s, "hide", 2, 2, |s, a| {
                        dep(
                            s,
                            c"hideHistory",
                            &[a[0], a[1], fields(s, &[("quiet", flag(s, true)?)])?],
                        )
                    })?;
                    then(
                        port(s, c"clearHistory", &[scope, reader, hide, a[2]])?,
                        c,
                        |c, a| {
                            let s = c.get(c"s")?;
                            let opts = spread(c.get(c"options")?)?;
                            opts.set(c"activeSessionId", c.get(c"active")?)?;
                            opts.set(c"overlay", operations(s)?.get(c"overlay")?.get(c"apply")?)?;
                            let p = port(
                                s,
                                c"historyPage",
                                &[
                                    c.get(c"scope")?,
                                    c.get(c"reader")?,
                                    s.get(c"deps")?.get(c"getChatState")?,
                                    opts,
                                ],
                            )?;
                            let r = spread(a[0])?;
                            r.set(c"messages", p.get(c"messages")?)?;
                            r.set(c"hasMore", p.get(c"hasMore")?)?;
                            Ok(r)
                        },
                    )
                })
            }),
            ("watchChatHistory", 3, 3, |s, a| {
                port(
                    s,
                    c"watchHistory",
                    &[
                        call(runtime(s)?, c"chatScope", &[a[0], a[1]])?,
                        a[1],
                        fields(
                            s,
                            &[
                                ("subscribe", s.get(c"deps")?.get(c"subscribeChat")?),
                                ("readMessages", history(s)?),
                                ("getState", s.get(c"deps")?.get(c"getChatState")?),
                                ("emit", a[2]),
                            ],
                        )?,
                    ],
                )
            }),
            ("guardAdmission", 2, 3, guard),
            ("updateReceiptText", 3, 3, update_receipt_text),
            ("accepts", 1, 1, |s, a| {
                let r = record(s, a[0])?;
                flag(
                    s,
                    r.truthy()?
                        && r.get(c"kind")?.is_string("chat")?
                        && !r.get(c"taskExecutionSlot")?.truthy()?
                        && !r.get(c"experimentalMode")?.truthy()?
                        && !r.get(c"type")?.is_string("aux")?
                        && !r.get(c"type")?.is_string("gateway")?,
                )
            }),
            ("open", 1, 1, open),
            ("owns", 1, 1, |s, a| owns(s, a[0])),
            ("sendFromSession", 2, 3, send_session),
            ("sendClientInput", 2, 3, send_client),
            ("sendTaskMessage", 2, 3, send_task),
            ("taskSummary", 1, 1, summary),
            ("migrateTaskSessions", 0, 0, migrate),
            ("artifactTaskTitle", 1, 1, |s, a| {
                or(get(s, "task", a[0])?.optional(c"title")?, null(s)?)
            }),
            ("taskEmployeeId", 1, 1, |s, a| {
                or(
                    get(s, "task", a[0])?.optional(c"assigneeEmployeeId")?,
                    null(s)?,
                )
            }),
            ("artifactTaskId", 1, 1, |s, a| {
                let owner_id = call(runtime(s)?, c"owns", a)?.optional(c"id")?;
                if owner_id.truthy()? {
                    return Ok(owner_id);
                }
                or(record(s, a[0])?.optional(c"taskBoundTaskId")?, null(s)?)
            }),
            ("proposeAttribution", 3, 3, |s, a| {
                runtime(s)?;
                call(s.get(c"candidates")?, c"propose", a)
            }),
            ("attributionCandidate", 1, 1, |s, a| {
                runtime(s)?;
                call(s.get(c"candidates")?, c"latest", a)
            }),
            ("recordAttributionDecision", 2, 3, |s, a| {
                store(s)?;
                let d = decisions(s)?;
                let input = spread(default_object(a[2])?)?;
                input.set(c"mode", call(s.get(c"settings")?, c"getMode", &[])?)?;
                call(d, c"record", &[a[0], a[1], input])
            }),
            ("contextSeed", 3, 3, |s, a| {
                let t = owns(s, a[0])?;
                if !t.truthy()? {
                    return Ok(a[1]);
                }
                if t.get(c"unavailable")?.truthy()? {
                    return Err(fail(s, "task_shell_state_unavailable"));
                }
                let snap = if a[2].truthy()? && !t.get(c"adopted")?.truthy()? {
                    snapshot(s, &mut [a[0], t.get(c"id")?, undef(s)?])?
                } else {
                    null(s)?
                };
                call(
                    store(s)?,
                    c"shellContextSeed",
                    &[
                        t.get(c"id")?,
                        flag(s, a[2].truthy()?)?,
                        or(a[1], text(s, "")?)?,
                        snap,
                    ],
                )
            }),
            ("prepareContext", 2, 2, |s, a| {
                if owns(s, a[0])?.truthy()? {
                    call(runtime(s)?, c"prepareContext", a)
                } else {
                    null(s)
                }
            }),
            ("close", 0, 0, |s, _| {
                s.catch(|| opt(s.get(c"runtime")?.optional(c"independent")?, c"stop", &[]))?;
                for (k, clear) in [
                    (c"healTimer", c"clearTimeout"),
                    (c"sweepTimer", c"clearInterval"),
                ] {
                    let t = s.get(k)?;
                    if t.truthy()? {
                        port(s, clear, &[t])?;
                        s.set(k, null(s)?)?;
                    }
                }
                opt(s.get(c"store")?, c"close", &[])?;
                undef(s)
            }),
        ],
    )?;
    for (name, k, n) in [
        ("chatScope", c"chatScope", 2),
        ("listTasks", c"listTasks", 0),
        ("taskGraphData", c"taskGraphData", 0),
        ("getSnapshot", c"getSnapshot", 1),
        ("stateTarget", c"stateTarget", 1),
        ("stateSources", c"stateSources", 1),
        ("purgeTasks", c"purgeTasks", 1),
        ("recentTasks", c"recentTasks", 2),
        ("refillContext", c"refillContext", 2),
        ("contextTrace", c"contextTrace", 3),
        ("settleAttribution", c"settleAttribution", 3),
        ("createTask", c"createStandalone", 1),
        ("assignEmployee", c"assignEmployee", 2),
        ("taskAccess", c"taskAccess", 1),
        ("taskAccessBatch", c"taskAccessBatch", 1),
        ("taskAccessBatchAsync", c"taskAccessBatchAsync", 1),
        ("taskEntry", c"bindPlannedTask", 2),
        ("relocateTask", c"relocateTask", 3),
    ] {
        out.define_key(
            text(s, name)?,
            function(s, name, n, n, move |s, a| call(runtime(s)?, k, a))?,
        )?;
    }
    for (name, key, n) in [
        ("retentionStart", c"retentionStart", 0),
        ("retentionActivity", c"retentionActivity", 1),
        ("retentionVisit", c"retentionVisit", 1),
    ] {
        out.define_key(
            text(s, name)?,
            function(s, name, n, n, move |s, a| call(store(s)?, key, a))?,
        )?;
    }
    for (name, owner, k, n) in [
        ("proposeSeparation", c"separation", c"propose", 3),
        ("taskSeparation", c"separation", c"forTask", 1),
        ("roleBindings", c"roles", c"current", 1),
        ("updateRoleBindings", c"roles", c"update", 2),
    ] {
        out.define_key(
            text(s, name)?,
            function(s, name, n, n, move |s, a| {
                call(runtime(s)?.get(owner)?, k, a)
            })?,
        )?;
    }
    for (name, k) in [("workspaceGroup", c"group"), ("isWorkspaceBusy", c"busy")] {
        out.define_key(text(s, name)?, s.get(c"workspace")?.get(k)?)?;
    }
    for (name, k, n) in [
        ("dispatchFromSession", c"dispatchFromSession", 1),
        ("contextSent", c"contextSent", 0),
        ("contextComplete", c"contextComplete", 0),
    ] {
        let env = crate::host_methods::env(s);
        let f = crate::host_methods::variadic_method(&env, s, name, n, move |s, a| {
            if name == "dispatchFromSession" {
                // Its named first parameter is forwarded even when JS omitted it.
                let missing = [undef(s)?];
                let args: &[_] = if a.is_empty() { &missing } else { a };
                if owns(s, args[0])?.optional(c"unavailable")?.truthy()? {
                    return Err(fail(s, "task_shell_state_unavailable"));
                }
                return call(runtime(s)?, k, args);
            }
            call(runtime(s)?, k, a)
        })?;
        out.define_key(text(s, name)?, crate::host_methods::raw(s, f.raw()))?;
    }
    Ok(out)
}
#[napi]
pub fn task_shell_owner_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let api = defaulted_methods(
        p,
        &[
            ("createTaskShellHost", 1, 1, create),
            ("mountTaskShellHostRoute", 1, 2, mount),
        ],
    )?;
    api.set(c"HOST_PATH", text(p, HOST_PATH)?)?;
    Ok(api.raw())
}

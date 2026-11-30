//! Synchronous session-admin composition over live host values. No JSON roundtrip:
//! undefined fields, Date objects, callbacks and Map identity stay intact.
use crate::host_api::*;
use napi_derive::napi;

fn source<'a>(d: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let resolve = d.get(c"resolveStateTarget")?;
    if !resolve.nullish()? {
        let target = resolve.call(d, &[id])?;
        if target.truthy()? {
            return Ok(target);
        }
    }
    fields(d, &[("executionSessionId", id)])
}
fn view<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let d = s.get(c"deps")?;
    let p = s.get(c"ports")?;
    let target = source(d, a[0])?;
    let id = target.get(c"executionSessionId")?;
    let record = call(d.get(c"records")?, c"get", &[id])?;
    let task = call(d, c"getTaskState", &[record])?;
    let status = call(d, c"getWorkspaceStatus", &[id])?;
    let status = if status.truthy()? {
        status
    } else {
        fields(
            s,
            &[
                ("status", text(s, "idle")?),
                ("lastActivity", num(s, 0.)?),
                ("runStartedAt", null(s)?),
                ("runEndedAt", null(s)?),
            ],
        )?
    };
    let summary = call(d, c"getSessionSummary", &[id])?;
    let out = spread(status)?;
    out.set(c"id", a[0])?;
    out.set(c"stateSource", target)?;
    let classify = task.get(c"classifyState")?;
    out.set(
        c"status",
        if classify.truthy()? {
            call(p, c"classifyDisplay", &[classify])?.get(c"cardStatus")?
        } else {
            status.get(c"status")?
        },
    )?;
    out.set(
        c"currentFile",
        fallback(status.get(c"currentFile")?, V::Null)?,
    )?;
    out.set(
        c"pendingNotes",
        call(d, c"pendingNotesFor", &[a[0]])?.get(c"length")?,
    )?;
    out.set(
        c"summary",
        fallback(summary.optional(c"summary")?, V::Null)?,
    )?;
    out.set(c"summaryAt", fallback(summary.optional(c"ts")?, V::Null)?)?;
    out.set(c"classifyState", fallback(classify, V::Null)?)?;
    out.set(c"goal", fallback(task.get(c"goal")?, V::from(""))?)?;
    out.set(
        c"taskShortCode",
        call(p, c"taskShortCode", &[task.get(c"taskId")?])?,
    )?;
    out.set(c"phase", fallback(task.get(c"phase")?, V::from("idle"))?)?;
    out.spread_from(call(p, c"auxVerdictStaleness", &[])?)?;
    Ok(out)
}
fn runtime<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let d = s.get(c"deps")?;
    let id = a[0];
    let r = a[1];
    let options = default_object(a[2])?;
    let include = with_default(options.get(c"includeMergeState")?, flag(s, true)?)?;
    let t = call(d.get(c"terminalSessions")?, c"get", &[id])?;
    let target = source(d, id)?;
    let eid = target.get(c"executionSessionId")?;
    let ch = call(d.get(c"chatSessions")?, c"get", &[eid])?;
    let is_chat = fallback(r.get(c"kind")?, V::from("terminal"))?.is_string("chat")?;
    let active = if ch.truthy()? {
        if ch.get(c"clients")?.get(c"size")?.explicit_number()? > 0. {
            flag(s, true)?
        } else {
            ch.get(c"isStreaming")?
        }
    } else {
        flag(s, false)?
    };
    let activity = if is_chat {
        call(d, c"chatLastActivity", &[eid, ch])?
    } else {
        null(s)?
    };
    let out = fields(
        s,
        &[
            (
                "cwd",
                if is_chat {
                    call(d, c"cwdForSession", &[r])?
                } else if t.truthy()? {
                    t.get(c"cwd")?
                } else {
                    r.get(c"cwd")?
                },
            ),
            ("sessionCwd", call(d, c"cwdForSession", &[r])?),
            (
                "createdAt",
                if t.truthy()? {
                    t.get(c"createdAt")?
                } else {
                    r.get(c"createdAt")?
                },
            ),
            ("terminalActive", flag(s, t.truthy()?)?),
            (
                "terminalLastActivity",
                if t.truthy()? {
                    t.get(c"lastActivity")?
                } else {
                    null(s)?
                },
            ),
            (
                "terminalClients",
                if t.truthy()? {
                    t.get(c"clients")?.get(c"size")?
                } else {
                    num(s, 0.)?
                },
            ),
            ("chatActive", active),
            ("chatLastActivity", activity),
            (
                "chatClients",
                if ch.truthy()? {
                    ch.get(c"clients")?.get(c"size")?
                } else {
                    num(s, 0.)?
                },
            ),
            ("effectiveModel", call(d, c"effectiveSessionModel", &[r])?),
            ("effectiveEffort", call(d, c"effectiveSessionEffort", &[r])?),
            (
                "subagent",
                call(d, c"serializeSubagent", &[r.get(c"subagent")?])?,
            ),
            (
                "lastActivity",
                if is_chat {
                    activity
                } else if t.truthy()? {
                    t.get(c"lastActivity")?
                } else {
                    null(s)?
                },
            ),
            (
                "clients",
                if is_chat {
                    if ch.truthy()? {
                        ch.get(c"clients")?.get(c"size")?
                    } else {
                        num(s, 0.)?
                    }
                } else if t.truthy()? {
                    t.get(c"clients")?.get(c"size")?
                } else {
                    num(s, 0.)?
                },
            ),
            (
                "active",
                if is_chat {
                    active
                } else {
                    flag(s, t.truthy()?)?
                },
            ),
            (
                "mergeState",
                if include.truthy()? && r.get(c"dirId")?.truthy()? {
                    call(
                        d,
                        c"mergeStateCached",
                        &[
                            call(d.get(c"directories")?, c"get", &[r.get(c"dirId")?])?,
                            r,
                        ],
                    )?
                } else {
                    null(s)?
                },
            ),
        ],
    )?;
    Ok(out)
}
fn present<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let session = a[0].get(c"session")?;
    let r = session.get(c"record")?;
    let rt = session.get(c"runtime")?;
    let f = a[0].get(c"facts")?;
    let out = fields(s, &[("id", r.get(c"id")?)])?;
    for (k, def) in [
        (c"label", V::Null),
        (c"cli", V::from("claude")),
        (c"kind", V::from("terminal")),
        (c"branch", V::Null),
    ] {
        out.set(k, fallback(r.get(k)?, def)?)?;
    }
    out.set(
        c"invalid",
        fallback(
            call(s.get(c"deps")?, c"getInvalidSession", &[r.get(c"id")?])?,
            V::Null,
        )?,
    )?;
    for k in [c"status", c"stateSource"] {
        out.set(k, f.get(k)?)?;
    }
    out.set(c"currentFile", fallback(f.get(c"currentFile")?, V::Null)?)?;
    out.set(c"lastActivity", f.get(c"lastActivity")?)?;
    for k in [c"runStartedAt", c"runEndedAt"] {
        out.set(k, fallback(f.get(k)?, V::Null)?)?;
    }
    out.set(c"clients", fallback(rt.get(c"clients")?, V::Number(0.))?)?;
    out.set(c"pendingNotes", f.get(c"pendingNotes")?)?;
    out.set(c"mergeState", rt.get(c"mergeState")?)?;
    out.set(c"summary", fallback(f.get(c"summary")?, V::Null)?)?;
    out.set(c"summaryTs", fallback(f.get(c"summaryAt")?, V::Null)?)?;
    for (k, def) in [
        (c"classifyState", V::Null),
        (c"goal", V::from("")),
        (c"taskShortCode", V::from("")),
        (c"phase", V::from("idle")),
    ] {
        out.set(k, fallback(f.get(k)?, def)?)?;
    }
    out.set(
        c"auxUnhealthy",
        flag(s, f.optional(c"auxUnhealthy")?.is_true()?)?,
    )?;
    out.set(
        c"auxUnhealthySince",
        fallback(f.optional(c"auxUnhealthySince")?, V::Null)?,
    )?;
    Ok(out)
}
fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let d = a[0];
    if !d.truthy()? || !object(d)? {
        return Err(d.type_error("[session-admin] dependencies are required"));
    }
    for k in [
        c"records",
        c"terminalSessions",
        c"chatSessions",
        c"directories",
    ] {
        let v = d.get(k)?;
        if !v.truthy()? || !callable(v.get(c"get")?)? {
            return Err(d.type_error(&format!(
                "[session-admin] {} must expose get()",
                k.to_string_lossy()
            )));
        }
    }
    for k in [c"records", c"directories"] {
        if !callable(d.get(k)?.get(c"values")?)? {
            return Err(d.type_error(&format!(
                "[session-admin] {} must expose values()",
                k.to_string_lossy()
            )));
        }
    }
    for k in [
        c"cwdForSession",
        c"chatLastActivity",
        c"effectiveSessionModel",
        c"effectiveSessionEffort",
        c"serializeSubagent",
        c"mergeStateCached",
        c"cliStateSummary",
        c"cliHandoffSummary",
        c"cliAvailabilitySummary",
        c"sessionProviderBaseUrl",
        c"getInvalidSession",
        c"getWorkspaceStatus",
        c"getSessionSummary",
        c"getTaskState",
        c"pendingNotesFor",
        c"getAuxRuntime",
        c"dispatchStateAction",
        c"runClassifyNow",
    ] {
        if !callable(d.get(k)?)? {
            return Err(d.type_error(&format!(
                "[session-admin] {} must be a function",
                k.to_string_lossy()
            )));
        }
    }
    if !callable(d.get(c"viewChatHistory")?)? && !callable(d.get(c"loadChatHistory")?)? {
        return Err(d.type_error("[session-admin] dependency missing: viewChatHistory"));
    }
    let s = fields(p, &[("ports", p), ("deps", d)])?;
    let records = map_port(d, "records")?;
    let read = function(s, "readSessionRuntime", 2, 3, runtime)?;
    let view_fn = function(s, "sessionView", 1, 1, view)?;
    let query = call(
        p,
        c"createSessionQueryService",
        &[fields(
            s,
            &[
                ("records", records),
                ("runtime", fields(s, &[("read", read)])?),
            ],
        )?],
    )?;
    let workspace = call(
        p,
        c"createWorkspaceService",
        &[fields(
            s,
            &[
                ("sessionQuery", query),
                ("directories", map_port(d, "directories")?),
                ("workspaceFacts", fields(s, &[("read", view_fn)])?),
            ],
        )?],
    )?;
    s.set(c"workspace", workspace)?;
    s.set(c"read", read)?;
    s.set(c"view", view_fn)?;
    let api = defaulted_methods(
        s,
        &[
            ("mountRoutes", 1, 2, |s, a| {
                let app = a[0];
                let options = default_object(a[1])?;
                let unattended = with_default(options.get(c"unattendedApp")?, null(s)?)?;
                if !app.truthy()? || !callable(app.get(c"get")?)? || !callable(app.get(c"post")?)? {
                    return Err(s.type_error("[session-admin] Express app is required"));
                }
                let p = s.get(c"ports")?;
                let d = s.get(c"deps")?;
                call(
                    p,
                    c"mountSessionAdminHostRoute",
                    &[
                        app,
                        fields(
                            s,
                            &[
                                ("deps", d),
                                ("sessionView", s.get(c"view")?),
                                ("readSessionRuntime", s.get(c"read")?),
                            ],
                        )?,
                    ],
                )?;
                if unattended.truthy()? {
                    call(p, c"mountUnattendedRoutes", &[unattended, d])?;
                }
                undef(s)
            }),
            ("workspaceSnapshot", 1, 1, |s, a| {
                let snapshot = call(
                    s.get(c"workspace")?,
                    c"snapshot",
                    &[
                        a[0],
                        fields(
                            s,
                            &[(
                                "presenter",
                                function(s, "legacyWorkspacePresenter", 1, 1, present)?,
                            )],
                        )?,
                    ],
                )?;
                if snapshot.truthy()? {
                    snapshot.get(c"sessions")
                } else {
                    array(s)
                }
            }),
        ],
    )?;
    let out = fields(
        s,
        &[
            ("mountRoutes", api.get(c"mountRoutes")?),
            ("sessionQuery", query),
            ("sessionWorkspace", workspace),
            ("workspaceSnapshot", api.get(c"workspaceSnapshot")?),
            ("sessionView", view_fn),
        ],
    )?;
    out.set(
        c"taskGoalPorts",
        methods(
            s,
            &[
                ("facts", 1, |s, a| {
                    call(
                        s.get(c"ports")?,
                        c"markTaskAchievedFacts",
                        &[s.get(c"deps")?, a[0]],
                    )
                }),
                ("write", 2, |s, a| {
                    call(
                        s.get(c"ports")?,
                        c"markTaskAchievedWrite",
                        &[s.get(c"deps")?, a[0], a[1]],
                    )
                }),
            ],
        )?
        .freeze()?,
    )?;
    out.freeze()
}
fn map_port<'a>(d: L<'a>, key: &str) -> Result<L<'a>> {
    let owner = fields(d, &[("deps", d), ("key", text(d, key)?)])?;
    methods(
        owner,
        &[
            ("list", 0, |s, _| {
                call(s.get(c"deps")?.get_key(s.get(c"key")?)?, c"values", &[])
            }),
            ("get", 1, |s, a| {
                call(s.get(c"deps")?.get_key(s.get(c"key")?)?, c"get", &[a[0]])
            }),
        ],
    )
}
#[napi]
pub fn session_admin_host_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let out = methods(p, &[("createSessionAdminRuntime", 1, create)])?;
    for k in [
        c"assistantText",
        c"latestAssistant",
        c"latestStringAssistant",
    ] {
        out.set(k, p.get(k)?)?;
    }
    Ok(out.raw())
}

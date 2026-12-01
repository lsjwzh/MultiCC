//! Internal session-admin operations. Live runtime objects and the single state writer are ports.
use crate::host_api::*;
use napi_derive::napi;
use std::ffi::CStr;
const HOST_PATH: &str = "/api/__host/session-admin";
fn assistant<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let m = a[0];
    if !m.truthy()? || !m.get(c"role")?.is_string("assistant")? {
        return text(p, "");
    }
    let c = m.get(c"content")?;
    if c.kind()? == sys::ValueType::napi_string {
        return Ok(c);
    }
    if !c.is_array()? {
        return text(p, "");
    }
    let parts = array(p)?;
    c.for_each(|block| {
        if block.truthy()? && block.get(c"type")?.is_string("text")? {
            call(
                parts,
                c"push",
                &[string(fallback(block.get(c"text")?, "".into())?)?],
            )?;
        }
        Ok(())
    })?;
    call(parts, c"join", &[text(p, " ")?])
}
fn latest<'a>(p: L<'a>, a: &mut [L<'a>], strings: bool) -> Result<L<'a>> {
    let source = a[0];
    let limit = with_default(a[1], num(p, 20.)?)?;
    if source.is_array()? {
        let length = source.get(c"length")?.number()? as u32;
        for i in (0..length).rev() {
            let m = source.element(i)?;
            if !m.truthy()? || !m.get(c"role")?.is_string("assistant")? {
                continue;
            }
            let c = m.get(c"content")?;
            if c.kind()? != sys::ValueType::napi_string && (strings || !c.is_array()?) {
                continue;
            }
            let t = if strings { c } else { assistant(p, &mut [m])? };
            if t.get(c"length")?.number()? >= limit.number()? {
                return if strings {
                    Ok(t)
                } else {
                    fields(p, &[("text", t), ("ts", fallback(m.get(c"ts")?, V::Null)?)])
                };
            }
        }
    }
    if strings {
        text(p, "")
    } else {
        fields(p, &[("text", text(p, "")?), ("ts", null(p)?)])
    }
}
fn id(b: L<'_>) -> Result<L<'_>> {
    string(fallback(b.get(c"id")?, "".into())?)
}
fn dep<'a>(s: L<'a>, key: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    call(s.get(c"deps")?, key, args)
}
fn chat<'a>(s: L<'a>, id: L<'a>) -> Result<L<'a>> {
    Ok(fallback(
        call(s.get(c"deps")?.get(c"chatSessions")?, c"get", &[id])?,
        V::Null,
    )?)
}
fn record<'a>(s: L<'a>, id: L<'a>) -> Result<L<'a>> {
    fallback(
        call(s.get(c"deps")?.get(c"records")?, c"get", &[id])?,
        V::Null,
    )
}
fn history<'a>(s: L<'a>, id: L<'a>) -> Result<L<'a>> {
    s.get(c"history")?.call_plain(&[id])
}
fn invoke(s: L<'_>) -> Result<L<'_>> {
    let b = s.get(c"body")?;
    let op = b.get(c"op")?;
    if op.kind()? != sys::ValueType::napi_string {
        return s.get(c"unknown");
    }
    match fold_string(op)?.as_str() {
        "records" => call(
            s.global()?.get(c"Array")?,
            c"from",
            &[s.get(c"deps")?.get(c"records")?],
        ),
        "list-dto" | "dir-dto" | "v1-dto" | "workspace-dto" => {
            let items = b.get(c"items")?;
            let items = if items.truthy()? { items } else { array(s)? };
            let frame = fields(s, &[("state", s), ("op", op)])?;
            call(
                items,
                c"map",
                &[function(frame, "project", 1, 1, |f, a| {
                    let s = f.get(c"state")?;
                    let r = a[0].get(c"record")?;
                    let sid = r.get(c"id")?;
                    let out = fields(s, &[("runtime", s.get(c"runtime")?.call_plain(&[sid, r])?)])?;
                    let op = f.get(c"op")?;
                    if op.is_string("v1-dto")? {
                        return Ok(out);
                    }
                    if op.is_string("workspace-dto")? {
                        out.set(c"facts", s.get(c"view")?.call_plain(&[sid])?)?;
                    } else {
                        out.set(
                            c"providerSelection",
                            call(
                                s.get(c"api")?,
                                c"providerSelectionDto",
                                &[r.get(c"providerSelection")?],
                            )?,
                        )?;
                        out.set(c"cliStates", dep(s, c"cliStateSummary", &[r])?)?;
                        out.set(c"pendingCliHandoff", dep(s, c"cliHandoffSummary", &[r])?)?;
                    }
                    if op.is_string("dir-dto")? || op.is_string("workspace-dto")? {
                        out.set(
                            c"invalid",
                            fallback(dep(s, c"getInvalidSession", &[sid])?, V::Null)?,
                        )?;
                    }
                    Ok(out)
                })?],
            )
        }
        "detail-dto" => {
            let r = b.get(c"record")?;
            let r = if r.truthy()? { r } else { fields(s, &[])? };
            fields(
                s,
                &[
                    (
                        "runtime",
                        s.get(c"runtime")?.call_plain(&[r.get(c"id")?, r])?,
                    ),
                    (
                        "providerSelection",
                        call(
                            s.get(c"api")?,
                            c"providerSelectionDto",
                            &[r.get(c"providerSelection")?],
                        )?,
                    ),
                    ("providerBaseUrl", dep(s, c"sessionProviderBaseUrl", &[r])?),
                    ("cliStates", dep(s, c"cliStateSummary", &[r])?),
                    ("cliAvailability", dep(s, c"cliAvailabilitySummary", &[])?),
                    ("pendingCliHandoff", dep(s, c"cliHandoffSummary", &[r])?),
                ],
            )
        }
        "directory" => fallback(
            call(s.get(c"deps")?.get(c"directories")?, c"get", &[id(b)?])?,
            V::Null,
        ),
        "record" => record(s, id(b)?),
        "guard-record" => {
            let r = record(s, id(b)?)?;
            let internal = r.optional(c"taskExecutionSlot")?.is_true()?;
            if internal {
                let logger = s.get(c"logger")?;
                if callable(logger.optional(c"warn")?)? {
                    let method = b.get(c"method")?;
                    call(
                        logger,
                        c"warn",
                        &[
                            text(s, "internal_execution_slot_public_access_denied")?,
                            fields(
                                s,
                                &[(
                                    "method",
                                    if method.kind()? == sys::ValueType::napi_string {
                                        method
                                    } else {
                                        null(s)?
                                    },
                                )],
                            )?,
                        ],
                    )?;
                }
            }
            fields(
                s,
                &[
                    ("record", r),
                    ("internal", flag(s, internal)?),
                    (
                        "taskStateWritable",
                        flag(s, callable(s.get(c"deps")?.get(c"setTaskState")?)?)?,
                    ),
                ],
            )
        }
        "task-state" => {
            let t = dep(s, c"getTaskState", &[record(s, id(b)?)?])?;
            let t = if t.truthy()? { t } else { fields(s, &[])? };
            let out = fields(s, &[])?;
            for key in [c"classifyState", c"goal", c"phase", c"goalState"] {
                out.set(key, with_default(t.get(key)?, null(s)?)?)?;
            }
            Ok(out)
        }
        "aux-entry" => {
            let aux = dep(s, c"getAuxRuntime", &[])?;
            let queue = aux.optional(c"queue")?;
            if !aux.truthy()? || !queue.truthy()? {
                return fields(s, &[("available", flag(s, false)?)]);
            }
            let r = record(s, aux.get(c"id")?)?;
            if !r.truthy()? {
                return fields(
                    s,
                    &[("available", flag(s, true)?), ("present", flag(s, false)?)],
                );
            }
            let last = queue.get(c"lastTaskTime")?;
            let entry = fields(
                s,
                &[
                    ("id", aux.get(c"id")?),
                    ("cwd", r.get(c"cwd")?),
                    ("createdAt", r.get(c"createdAt")?),
                    (
                        "lastActivity",
                        if last.truthy()? {
                            s.global()?.get(c"Date")?.construct(&[last])?
                        } else {
                            null(s)?
                        },
                    ),
                    ("clients", queue.get(c"clients")?.get(c"size")?),
                    ("active", queue.get(c"processing")?),
                    ("type", text(s, "aux")?),
                    ("label", fallback(r.get(c"label")?, "AI Assistant".into())?),
                    ("auxStatus", call(queue, c"getStatus", &[])?),
                ],
            )?;
            fields(
                s,
                &[
                    ("available", flag(s, true)?),
                    ("present", flag(s, true)?),
                    ("entry", entry),
                ],
            )
        }
        "history" => match s.catch(|| history(s, id(b)?))? {
            Some(h) => fields(
                s,
                &[
                    ("failed", flag(s, false)?),
                    ("history", if h.is_array()? { h } else { array(s)? }),
                ],
            ),
            None => fields(s, &[("failed", flag(s, true)?)]),
        },
        "chat-flag" => {
            let c = chat(s, id(b)?)?;
            fields(
                s,
                &[
                    ("exists", flag(s, c.truthy()?)?),
                    ("streaming", flag(s, c.optional(c"isStreaming")?.truthy()?)?),
                ],
            )
        }
        "reply" => Ok(s
            .catch(|| latest(s, &mut [history(s, id(b)?)?, num(s, 20.)?], true))?
            .unwrap_or(text(s, "")?)),
        "enqueue" => {
            let sid = id(b)?;
            let c = chat(s, sid)?;
            if !c.truthy()? {
                return null(s);
            }
            let previous = c.get(c"currentAssistantText")?;
            c.set(
                c"currentAssistantText",
                string(fallback(b.get(c"reply")?, "".into())?)?,
            )?;
            let result = dep(
                s,
                c"runClassifyNow",
                &[c, sid, fields(s, &[("manual", flag(s, true)?)])?],
            );
            // Restore even if the callback throws, preserving the original exception.
            let exception = if result.is_err() {
                s.exception_value()?
            } else {
                None
            };
            c.set(c"currentAssistantText", previous)?;
            if let Some(e) = exception {
                return Err(e.throw_error());
            }
            result?;
            null(s)
        }
        "dispatch-state" => {
            let sid = id(b)?;
            dep(
                s,
                c"dispatchStateAction",
                &[
                    fields(
                        s,
                        &[
                            ("state", text(s, "D")?),
                            ("goal", fallback(b.get(c"goal")?, "".into())?),
                            ("phase", fallback(b.get(c"phase")?, "".into())?),
                        ],
                    )?,
                    fields(
                        s,
                        &[
                            ("sessionName", sid),
                            ("sessionId", sid),
                            ("cs", chat(s, sid)?),
                            ("isTerminal", flag(s, b.get(c"isTerminal")?.is_true()?)?),
                        ],
                    )?,
                ],
            )?;
            null(s)
        }
        "set-goal-achieved" => {
            dep(
                s,
                c"setTaskState",
                &[
                    id(b)?,
                    fields(
                        s,
                        &[
                            (
                                "goalState",
                                s.get(c"api")?.get(c"GOAL_STATES")?.get(c"achieved")?,
                            ),
                            (
                                "goalStateManualAt",
                                call(s.global()?.get(c"Date")?, c"now", &[])?,
                            ),
                        ],
                    )?,
                ],
            )?;
            null(s)
        }
        "run-classify" => {
            let sid = id(b)?;
            let c = chat(s, sid)?;
            if c.truthy()? {
                c.set(
                    c"currentAssistantText",
                    string(fallback(b.get(c"text")?, "".into())?)?,
                )?;
                dep(s, c"runClassifyNow", &[c, sid])?;
            }
            null(s)
        }
        _ => s.get(c"unknown"),
    }
}
fn mount<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let app = a[0];
    if !app.truthy()? || !callable(app.get(c"post")?)? {
        return Err(p.type_error("[session-admin-host] Express-compatible app is required"));
    }
    let o = default_object(a[1])?;
    let d = o.get(c"deps")?;
    if !d.truthy()? || !object(d)? {
        return Err(p.type_error("[session-admin-host] dependencies are required"));
    }
    for key in [c"records", c"directories", c"chatSessions"] {
        let v = d.get(key)?;
        if !v.truthy()? || !callable(v.get(c"get")?)? {
            return Err(p.type_error(&format!(
                "[session-admin-host] {} must expose get()",
                key.to_string_lossy()
            )));
        }
    }
    for key in [
        c"getTaskState",
        c"dispatchStateAction",
        c"runClassifyNow",
        c"getInvalidSession",
        c"cliStateSummary",
        c"cliHandoffSummary",
        c"cliAvailabilitySummary",
        c"sessionProviderBaseUrl",
        c"getAuxRuntime",
    ] {
        if !callable(d.get(key)?)? {
            return Err(p.type_error(&format!(
                "[session-admin-host] dependency missing: {}",
                key.to_string_lossy()
            )));
        }
    }
    let h = if callable(d.get(c"viewChatHistory")?)? {
        d.get(c"viewChatHistory")?
    } else {
        d.get(c"loadChatHistory")?
    };
    if !callable(h)? {
        return Err(p.type_error("[session-admin-host] dependency missing: viewChatHistory"));
    }
    if !callable(o.get(c"sessionView")?)? || !callable(o.get(c"readSessionRuntime")?)? {
        return Err(p.type_error("[session-admin-host] runtime ports are required"));
    }
    let logger = d.get(c"logger")?;
    let local = o.get(c"isLocal")?;
    let s = fields(
        p,
        &[
            ("api", p),
            ("deps", d),
            ("history", h),
            ("view", o.get(c"sessionView")?),
            ("runtime", o.get(c"readSessionRuntime")?),
            (
                "logger",
                if logger.truthy()? {
                    logger
                } else {
                    p.global()?.get(c"console")?
                },
            ),
            (
                "local",
                if local.truthy()? {
                    local
                } else {
                    p.get(c"isLocal")?
                },
            ),
            ("unknown", fields(p, &[])?),
        ],
    )?;
    call(
        app,
        c"post",
        &[
            text(p, HOST_PATH)?,
            function(s, "sessionAdminHost", 2, 2, |s, a| {
                if !s.get(c"local")?.call_plain(&[a[0]])?.truthy()? {
                    return error(a[1], 404, "not found", false);
                }
                let b = a[0].get(c"body")?;
                let request = spread(s)?;
                request.set(
                    c"body",
                    if b.truthy()? && object(b)? && !b.is_array()? {
                        b
                    } else {
                        fields(s, &[])?
                    },
                )?;
                request.set(c"res", a[1])?;
                let result = then(undef(s)?, request, |s, _| invoke(s))?;
                call(
                    result,
                    c"then",
                    &[
                        function(request, "success", 1, 1, |s, a| {
                            if a[0].equals(s.get(c"unknown")?)? {
                                return error(s.get(c"res")?, 400, "unknown host operation", false);
                            }
                            send(s.get(c"res")?, None, with_default(a[0], null(s)?)?)
                        })?,
                        function(request, "failure", 1, 1, |s, a| {
                            let l = s.get(c"logger")?;
                            if callable(l.optional(c"error")?)? {
                                call(
                                    l,
                                    c"error",
                                    &[
                                        text(s, "[session-admin-host] operation failed")?,
                                        s.get(c"body")?.get(c"op")?,
                                        a[0],
                                    ],
                                )?;
                            }
                            error(s.get(c"res")?, 500, "host operation failed", false)
                        })?,
                    ],
                )
            })?,
        ],
    )?;
    undef(p)
}
#[napi]
pub fn session_admin_route_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let out = defaulted_methods(
        p,
        &[
            ("assistantText", 1, 1, assistant),
            ("latestAssistant", 1, 2, |p, a| latest(p, a, false)),
            ("latestStringAssistant", 1, 2, |p, a| latest(p, a, true)),
            ("mountSessionAdminHostRoute", 1, 2, mount),
        ],
    )?;
    out.set(c"HOST_PATH", text(p, HOST_PATH)?)?;
    Ok(out.raw())
}

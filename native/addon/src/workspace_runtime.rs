//! Workspace composition over existing native state/queue/socket owners.
//! All live references are V8-reachable through bound host methods and anchors;
//! no Rust lock or borrow spans a host callback. Node supplies only WS/timer IO.
use crate::host_api::*;
use napi_derive::napi;
use std::ffi::CStr;

fn dep(s: L<'_>) -> Result<L<'_>> {
    s.get(c"deps")
}
fn socket<'a>(s: L<'a>, method: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    call(s.get(c"sockets")?, method, args)
}
fn raw<'a>(s: L<'a>, dir: L<'a>, payload: L<'a>) -> Result<L<'a>> {
    socket(s, c"publish", &[dir, payload, s.get(c"socketPorts")?])?;
    undef(s)
}
fn optional_call<'a>(d: L<'a>, key: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    let f = d.get(key)?;
    if f.nullish()? {
        undef(d)
    } else {
        f.call(d, args)
    }
}
fn prepare<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let data = json_call(p, c"stringify", call(p, c"createWsEnvelope", &[a[0]])?)?;
    let bytes = data.coerce_string()?.to_string_lossy().len();
    fields(
        p,
        &[
            ("data", data),
            ("bytes", num(p, bytes as f64)?),
            ("key", call(p.get(c"native")?, c"wsCoalesceKey", &[data])?),
        ],
    )
}
fn publish<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let d = dep(s)?;
    let id = a[0];
    let view = optional_call(s.get(c"options")?, c"sessionView", &[id])?;
    let record = call(d.get(c"records")?, c"get", &[id])?;
    if !view.truthy()? || !record.truthy()? {
        return undef(s);
    }
    let envelope = fields(
        s,
        &[
            ("sessionId", id),
            ("stateSource", view.get(c"stateSource")?),
        ],
    )?;
    let dir = record.get(c"dirId")?;
    let task = fields(s, &[("type", text(s, "task_state")?)])?;
    task.spread_from(envelope)?;
    for k in [c"classifyState", c"goal", c"phase", c"taskShortCode"] {
        task.set(k, view.get(k)?)?;
    }
    task.set(
        c"auxUnhealthy",
        flag(s, view.get(c"auxUnhealthy")?.is_true()?)?,
    )?;
    task.set(
        c"auxUnhealthySince",
        fallback(view.get(c"auxUnhealthySince")?, V::Null)?,
    )?;
    raw(s, dir, task)?;
    let dir = record.get(c"dirId")?;
    let status = fields(s, &[("type", text(s, "status")?)])?;
    status.spread_from(envelope)?;
    for k in [
        c"status",
        c"currentFile",
        c"lastActivity",
        c"runStartedAt",
        c"runEndedAt",
    ] {
        status.set(k, view.get(k)?)?;
    }
    raw(s, dir, status)?;
    let dir = record.get(c"dirId")?;
    let summary = fields(s, &[("type", text(s, "summary")?)])?;
    summary.spread_from(envelope)?;
    let goal = view.get(c"goal")?;
    summary.set(
        c"summary",
        if goal.truthy()? {
            goal
        } else {
            fallback(view.get(c"summary")?, V::from(""))?
        },
    )?;
    summary.set(c"ts", fallback(view.get(c"summaryAt")?, V::Null)?)?;
    raw(s, dir, summary)?;
    let execution = view.get(c"stateSource")?.optional(c"executionSessionId")?;
    let execution = if execution.truthy()? { execution } else { id };
    let dir = record.get(c"dirId")?;
    let queue = fields(s, &[("type", text(s, "session_queue_status")?)])?;
    queue.spread_from(call(
        s.get(c"queues")?,
        c"view",
        &[id, execution, view.get(c"stateSource")?, s.get(c"clock")?],
    )?)?;
    queue.spread_from(envelope)?;
    raw(s, dir, queue)
}
fn broadcast<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let d = s.get(c"options")?;
    let payload = a[1];
    let kind = payload.get(c"type")?;
    let state = ["status", "summary", "task_state", "session_queue_status"]
        .iter()
        .try_fold(false, |yes, k| {
            Ok::<_, napi::Error>(yes || kind.is_string(k)?)
        })?;
    if !state || !payload.get(c"sessionId")?.truthy()? || !d.get(c"resolveStateTarget")?.truthy()? {
        return raw(s, a[0], payload);
    }
    let resolve = d.get(c"resolveStateTarget")?;
    let target = resolve.call(d, &[payload.get(c"sessionId")?])?;
    if target
        .get(c"executionSessionId")?
        .equals(payload.get(c"sessionId")?)?
    {
        let value = if payload.get(c"type")?.is_string("session_queue_status")? {
            let value = spread(payload)?;
            value.spread_from(call(
                s.get(c"queues")?,
                c"project",
                &[
                    payload.get(c"sessionId")?,
                    payload,
                    target,
                    s.get(c"clock")?,
                ],
            )?)?;
            value
        } else {
            payload
        };
        raw(s, a[0], value)?;
    }
    let sources_fn = d.get(c"stateSources")?;
    let sources = if sources_fn.nullish()? {
        undef(s)?
    } else {
        sources_fn.call(d, &[payload.get(c"sessionId")?])?
    };
    let sources = s.global()?.get(c"Set")?.construct(&[if sources.truthy()? {
        sources
    } else {
        array(s)?
    }])?;
    if !target
        .get(c"executionSessionId")?
        .equals(payload.get(c"sessionId")?)?
    {
        call(sources, c"add", &[payload.get(c"sessionId")?])?;
    }
    sources.for_each(|id| {
        if !id.equals(payload.get(c"sessionId")?)?
            || !target.get(c"executionSessionId")?.equals(id)?
        {
            publish(s, &mut [id])?;
        }
        Ok(())
    })?;
    undef(s)
}
fn queue_set<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let options = default_object(a[2])?;
    let emit = with_default(options.get(c"broadcast")?, flag(s, true)?)?;
    let record = call(dep(s)?.get(c"records")?, c"get", &[a[0]])?;
    if !record.truthy()?
        || record.get(c"type")?.is_string("aux")?
        || record.get(c"type")?.is_string("gateway")?
    {
        return null(s);
    }
    let update = call(s.get(c"queues")?, c"update", &[a[0], a[1]])?;
    let value = update.get(c"value")?;
    if emit.truthy()? && update.get(c"changed")?.truthy()? {
        let dir = record.get(c"dirId")?;
        let event = fields(s, &[("type", text(s, "session_queue_status")?)])?;
        event.spread_from(value)?;
        broadcast(s, &mut [dir, event])?;
    }
    Ok(value)
}
fn queue_snapshot<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let d = dep(s)?;
    let out = array(s)?;
    let records = array(s)?;
    // Spread then filter completes before resolving any targets (reentrant ports).
    call(d.get(c"records")?, c"values", &[])?.for_each(|r| {
        call(records, c"push", &[r])?;
        Ok(())
    })?;
    let selected = array(s)?;
    records.for_each(|r| {
        if r.get(c"dirId")?.equals(a[0])? {
            call(selected, c"push", &[r])?;
        }
        Ok(())
    })?;
    selected.for_each(|r| {
        let options = s.get(c"options")?;
        let resolve = options.get(c"resolveStateTarget")?;
        let target = if resolve.nullish()? {
            undef(s)?
        } else {
            resolve.call(options, &[r.get(c"id")?])?
        };
        let eid = target.optional(c"executionSessionId")?;
        let eid = if eid.truthy()? { eid } else { r.get(c"id")? };
        if target.truthy()? {
            call(
                out,
                c"push",
                &[call(
                    s.get(c"queues")?,
                    c"view",
                    &[r.get(c"id")?, eid, target, s.get(c"clock")?],
                )?],
            )?;
        } else {
            let q = call(s.get(c"queues")?, c"get", &[eid])?;
            if q.truthy()? {
                let q = spread(q)?;
                q.set(c"sessionId", r.get(c"id")?)?;
                call(out, c"push", &[q])?;
            }
        }
        Ok(())
    })?;
    Ok(out)
}
fn getter<'a>(out: L<'a>, s: L<'a>, run: Action) -> Result<()> {
    call(
        out.global()?.get(c"Object")?,
        c"defineProperty",
        &[
            out,
            text(s, "size")?,
            fields(
                s,
                &[
                    ("get", function(s, "get size", 0, 0, run)?),
                    ("enumerable", flag(s, true)?),
                    ("configurable", flag(s, true)?),
                ],
            )?,
        ],
    )?;
    Ok(())
}
fn watch<'a>(s: L<'a>, ws: L<'a>, id: L<'a>) -> Result<()> {
    ws.assign(c"_multiccWorkspaceClientId", id)?;
    let owner = fields(s, &[("runtime", s), ("id", id)])?;
    call(
        ws,
        c"on",
        &[
            text(s, "pong")?,
            function(owner, "pong", 0, 0, |o, _| {
                socket(o.get(c"runtime")?, c"onPong", &[o.get(c"id")?])
            })?,
        ],
    )?;
    call(
        ws,
        c"on",
        &[
            text(s, "close")?,
            function(owner, "close", 0, 0, |o, _| {
                let s = o.get(c"runtime")?;
                socket(s, c"detach", &[o.get(c"id")?, s.get(c"socketPorts")?])
            })?,
        ],
    )?;
    Ok(())
}
fn air_url(url: L<'_>) -> Result<bool> {
    if url.nullish()? {
        return Ok(false);
    }
    call(url.get(c"searchParams")?, c"get", &[text(url, "air")?])?.is_string("1")
}
fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let d = a[0];
    if !d.truthy()? || !object(d)? {
        return Err(d.type_error("[workspace] options are required"));
    }
    for k in [c"records", c"directories", c"chatSessions"] {
        let v = d.get(k)?;
        if !v.truthy()?
            || !callable(v.get(c"get")?)?
            || !callable(v.get_key(v.global()?.get(c"Symbol")?.get(c"iterator")?)?)?
        {
            return Err(d.type_error(&format!(
                "[workspace] {} map is required",
                k.to_string_lossy()
            )));
        }
    }
    for k in [
        c"workspaceSnapshot",
        c"recentEvents",
        c"mergeState",
        c"setTaskState",
        c"saveBestEffort",
    ] {
        if !callable(d.get(k)?)? {
            return Err(d.type_error(&format!(
                "[workspace] missing dependency: {}",
                k.to_string_lossy()
            )));
        }
    }
    let captured = pick(
        d,
        &[
            c"records",
            c"directories",
            c"chatSessions",
            c"workspaceSnapshot",
            c"recentEvents",
            c"mergeState",
            c"setTaskState",
            c"saveBestEffort",
        ],
    )?;
    let clock = d.get(c"clock")?;
    let clock = if clock.truthy()? {
        clock
    } else {
        d.global()?.get(c"Date")?.get(c"now")?
    };
    if !callable(clock)? {
        return Err(d.type_error("[workspace] clock must be a function"));
    }
    let transport = fields(
        p,
        &[
            ("metrics", fallback(d.get(c"metrics")?, V::Null)?),
            ("logger", fallback(d.get(c"logger")?, V::Null)?),
        ],
    )?;
    let s = fields(
        p,
        &[
            ("deps", captured),
            ("options", d),
            ("clock", clock),
            ("air", null(p)?),
        ],
    )?;
    let native = p.get(c"native")?;
    for (key, class) in [
        (c"state", c"RustWorkspaceState"),
        (c"sockets", c"RustWorkspaceSockets"),
    ] {
        let anchor = fields(s, &[])?;
        let owner = native.get(class)?.construct(&[anchor])?;
        let symbol = s
            .global()?
            .get(c"Symbol")?
            .call_plain(&[text(s, "workspace host references")?])?;
        call(
            s.global()?.get(c"Object")?,
            c"defineProperty",
            &[owner, symbol, fields(s, &[("value", anchor)])?],
        )?;
        s.set(key, owner)?;
    }
    s.set(
        c"queues",
        native.get(c"RustWorkspaceQueues")?.construct(&[])?,
    )?;
    let state_ports = pick(
        captured,
        &[
            c"records",
            c"directories",
            c"chatSessions",
            c"mergeState",
            c"setTaskState",
            c"saveBestEffort",
        ],
    )?;
    state_ports.set(c"clock", clock)?;
    state_ports.set(c"broadcast", function(s, "broadcast", 2, 2, broadcast)?)?;
    s.set(c"statePorts", state_ports)?;
    let ports = call(
        p,
        c"socketPorts",
        &[
            s.get(c"sockets")?,
            transport,
            function(p, "prepareFrame", 1, 1, prepare)?,
        ],
    )?;
    ports.spread_from(methods(
        s,
        &[
            ("directoriesHas", 1, |s, a| {
                call(dep(s)?.get(c"directories")?, c"has", a)
            }),
            ("workspaceSnapshot", 1, |s, a| {
                dep(s)?.get(c"workspaceSnapshot")?.call_plain(a)
            }),
            ("queueSnapshot", 1, queue_snapshot),
            ("events", 1, |s, a| {
                dep(s)?.get(c"recentEvents")?.call_plain(a)
            }),
            ("directoriesEntries", 0, |s, _| {
                let out = array(s)?;
                dep(s)?.get(c"directories")?.for_each(|v| {
                    call(out, c"push", &[v])?;
                    Ok(())
                })?;
                Ok(out)
            }),
            ("notify", 3, |_, a| a[0].call_plain(&a[1..])),
            ("now", 0, |s, _| s.get(c"clock")?.call_plain(&[])),
        ],
    )?)?;
    s.set(c"socketPorts", ports)?;
    let out = defaulted_methods(
        s,
        &[
            ("broadcast", 2, 2, broadcast),
            ("publishSessionView", 1, 1, publish),
            ("setSummary", 2, 2, |s, a| {
                call(
                    s.get(c"state")?,
                    c"setSummary",
                    &[a[0], a[1], s.get(c"statePorts")?],
                )
            }),
            ("setStatus", 2, 2, |s, a| {
                call(
                    s.get(c"state")?,
                    c"setStatus",
                    &[a[0], a[1], s.get(c"statePorts")?],
                )
            }),
            ("setQueueStatus", 2, 3, queue_set),
            ("hydrateQueueStatuses", 1, 1, |s, a| {
                let mut n = 0.;
                if a[0].is_array()? {
                    a[0].for_each(|v| {
                        if v.optional(c"sessionId")?.truthy()?
                            && queue_set(
                                s,
                                &mut [
                                    v.get(c"sessionId")?,
                                    v,
                                    fields(s, &[("broadcast", flag(s, false)?)])?,
                                ],
                            )?
                            .truthy()?
                        {
                            n += 1.;
                        }
                        Ok(())
                    })?;
                }
                num(s, n)
            }),
            ("attachWorkspace", 3, 3, |s, a| {
                let dir = call(a[1].get(c"searchParams")?, c"get", &[text(s, "dirId")?])?;
                let dir = fallback(dir, V::from(""))?;
                let f = if a[2].truthy()? {
                    a[2]
                } else {
                    fields(s, &[])?
                };
                let id = socket(
                    s,
                    c"attachWorkspace",
                    &[a[0], dir, f, s.get(c"socketPorts")?],
                )?;
                if !id.truthy()? {
                    return flag(s, false);
                }
                watch(s, a[0], id)?;
                flag(s, true)
            }),
            ("attachMeta", 3, 3, |s, a| {
                if air_url(a[1])? && s.get(c"air")?.truthy()? {
                    return call(s.get(c"air")?, c"attach", &a[..2]);
                }
                let f = if a[2].truthy()? {
                    a[2]
                } else {
                    fields(s, &[])?
                };
                let id = socket(s, c"attachMeta", &[a[0], f, s.get(c"socketPorts")?])?;
                if !id.truthy()? {
                    return flag(s, false);
                }
                watch(s, a[0], id)?;
                flag(s, true)
            }),
            ("ownsSocket", 1, 1, |s, a| {
                let url = a[0];
                if !url.truthy()? {
                    return flag(s, false);
                }
                if url.get(c"pathname")?.is_string("/ws/workspace")? {
                    return flag(s, true);
                }
                flag(
                    s,
                    url.get(c"pathname")?.is_string("/ws/meta")?
                        && !(air_url(url)? && s.get(c"air")?.truthy()?),
                )
            }),
            ("socketStats", 1, 1, |s, a| {
                let id = a[0].optional(c"_multiccWorkspaceClientId")?;
                if !id.truthy()? {
                    null(s)
                } else {
                    socket(s, c"socketStats", &[id])
                }
            }),
            ("tickHeartbeat", 0, 0, |s, _| {
                socket(s, c"tickHeartbeat", &[s.get(c"socketPorts")?])?;
                undef(s)
            }),
            ("subscribe", 1, 1, |s, a| {
                let id = socket(s, c"subscribe", a)?;
                function(
                    fields(s, &[("runtime", s), ("id", id)])?,
                    "unsubscribe",
                    0,
                    0,
                    |o, _| socket(o.get(c"runtime")?, c"unsubscribe", &[o.get(c"id")?]),
                )
            }),
            ("setAirSync", 1, 1, |s, a| {
                s.set(c"air", a[0])?;
                undef(s)
            }),
            ("close", 0, 0, |s, _| {
                let air = s.get(c"air")?;
                let drained = if air.nullish()? {
                    undef(s)?
                } else {
                    call(air, c"close", &[])?
                };
                socket(s, c"close", &[s.get(c"socketPorts")?])?;
                Ok(drained)
            }),
        ],
    )?;
    for (key, kind, method) in [
        (c"status", "status", c"status"),
        (c"summaries", "summary", c"summary"),
    ] {
        let o = fields(
            s,
            &[
                ("state", s.get(c"state")?),
                ("kind", text(s, kind)?),
                ("method", text(s, method.to_str().unwrap())?),
            ],
        )?;
        let v = methods(
            o,
            &[
                ("get", 1, |o, a| {
                    o.get(c"state")?
                        .get_key(o.get(c"method")?)?
                        .call(o.get(c"state")?, a)
                }),
                ("has", 1, |o, a| {
                    call(o.get(c"state")?, c"has", &[o.get(c"kind")?, a[0]])
                }),
                ("delete", 1, |o, a| {
                    call(o.get(c"state")?, c"delete", &[o.get(c"kind")?, a[0]])
                }),
            ],
        )?;
        getter(v, o, |o, _| {
            call(o.get(c"state")?, c"size", &[o.get(c"kind")?])
        })?;
        out.set(key, v.freeze()?)?;
    }
    let queues = methods(
        s,
        &[
            ("get", 1, |s, a| call(s.get(c"queues")?, c"get", a)),
            ("has", 1, |s, a| call(s.get(c"queues")?, c"has", a)),
        ],
    )?;
    getter(queues, s, |s, _| s.get(c"queues")?.get(c"size"))?;
    out.set(c"queueStatuses", queues.freeze()?)?;
    let clients = methods(
        s,
        &[
            ("get", 1, |s, a| {
                let size = socket(s, c"clientCount", a)?;
                if !size.truthy()? {
                    return undef(s);
                }
                let o = fields(s, &[("runtime", s), ("dir", a[0])])?;
                let v = methods(
                    o,
                    &[("has", 1, |o, a| {
                        socket(o.get(c"runtime")?, c"hasClient", &[o.get(c"dir")?, a[0]])
                    })],
                )?;
                fields(s, &[("size", size), ("has", v.get(c"has")?)])?.freeze()
            }),
            ("has", 1, |s, a| {
                flag(s, socket(s, c"clientCount", a)?.number()? > 0.)
            }),
        ],
    )?;
    getter(clients, s, |s, _| socket(s, c"directoryCount", &[]))?;
    out.set(c"clients", clients.freeze()?)?;
    let meta = fields(s, &[])?;
    getter(meta, s, |s, _| socket(s, c"fleetLen", &[]))?;
    out.set(c"metaClients", meta.freeze()?)?;
    out.set(
        c"events",
        methods(
            s,
            &[
                ("has", 1, |s, a| socket(s, c"hasEvents", a)),
                ("recent", 1, |s, a| socket(s, c"recentEvents", a)),
                ("hydrate", 2, |s, a| socket(s, c"hydrateEvents", a)),
                ("append", 2, |s, a| socket(s, c"appendEvent", a)),
            ],
        )?
        .freeze()?,
    )?;
    call(s.get(c"state")?, c"hydrate", &[state_ports])?;
    let ordered = pick(
        out,
        &[
            c"status",
            c"clients",
            c"summaries",
            c"queueStatuses",
            c"metaClients",
            c"events",
            c"broadcast",
            c"publishSessionView",
            c"setSummary",
            c"setStatus",
            c"setQueueStatus",
            c"hydrateQueueStatuses",
            c"attachWorkspace",
            c"attachMeta",
            c"ownsSocket",
            c"socketStats",
            c"tickHeartbeat",
            c"subscribe",
            c"setAirSync",
            c"close",
        ],
    )?;
    ordered.freeze()
}
#[napi]
pub fn workspace_runtime_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let out = methods(
        p,
        &[
            ("createWorkspaceRuntime", 1, create),
            ("prepareFrame", 1, prepare),
        ],
    )?;
    let initial = call(p.get(c"native")?, c"sessionStateInitial", &[])?;
    let empty = fields(
        p,
        &[
            ("status", initial.get(c"status")?),
            ("currentFile", null(p)?),
            ("lastActivity", initial.get(c"lastActivity")?),
            ("runStartedAt", initial.get(c"runStartedAt")?),
            ("runEndedAt", initial.get(c"runEndedAt")?),
        ],
    )?;
    out.set(c"EMPTY_STATUS", empty.freeze()?)?;
    Ok(out.raw())
}

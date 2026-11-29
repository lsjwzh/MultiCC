use super::*;
pub(super) fn lane<'a>(p: L<'a>, t: L<'a>) -> Result<L<'a>> {
    let lane = t.optional(c"lane")?;
    if lane.is_string("serial")? || lane.is_string("pool")? {
        return Ok(lane);
    }
    let kind = t.optional(c"type")?;
    text(
        p,
        if kind.truthy()? && has(p.get(c"serialTypes")?, kind)? {
            "serial"
        } else {
            "pool"
        },
    )
}
pub(super) fn key<'a>(p: L<'a>, t: L<'a>) -> Result<L<'a>> {
    if !t.truthy()? {
        return null(p);
    }
    if lane(p, t)?.is_string("serial")? {
        return text(p, "__aux_serial_lane__");
    }
    let key = t.get(c"key")?;
    if key.truthy()? {
        return Ok(key);
    }
    let meta = t.get(c"meta")?;
    for k in [c"sessionName", c"sid", c"sessionId"] {
        let v = meta.optional(k)?;
        if v.truthy()? {
            return Ok(v);
        }
    }
    null(p)
}
fn for_session<'a>(t: L<'a>, id: L<'a>) -> Result<bool> {
    let m = t.optional(c"meta")?;
    Ok(m.optional(c"sessionName")?.equals(id)? || m.optional(c"sid")?.equals(id)?)
}
fn can<'a>(o: L<'a>, t: L<'a>) -> Result<bool> {
    let queue = q(o)?;
    let run = queue.get(c"running")?;
    let p = root(o)?;
    let serial = lane(p, t)?.is_string("serial")?;
    let key = key(p, t)?;
    let mut pool = 0;
    let mut allowed = true;
    run.for_each_while(|r| {
        let is_serial = lane(p, r)?.is_string("serial")?;
        if serial && is_serial || key.truthy()? && key.equals(self::key(p, r)?)? {
            allowed = false;
            return Ok(false);
        }
        if !is_serial {
            pool += 1
        }
        Ok(true)
    })?;
    Ok(allowed && (serial || f64::from(pool) < queue.get(c"concurrency")?.number()?))
}
fn pump<'a>(o: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let queue = q(o)?;
    let items = queue.get(c"queue")?;
    let mut i = 0;
    while i < length(items)? {
        let task = items.element(i)?;
        if !call(queue, c"canStart", &[task])?.truthy()? {
            i += 1;
            continue;
        }
        call(items, c"splice", &[num(o, i.into())?, num(o, 1.)?])?;
        push(queue.get(c"running")?, task)?;
        let work = call(queue, c"runSlot", &[task])?;
        call(
            work,
            c"catch",
            &[function(o, "ignore", 0, 0, |s, _| undef(s))?],
        )?;
        i = 0;
    }
    undef(o)
}
fn enqueue<'a>(o: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let deps = d(o)?;
    if deps.get(c"isShuttingDown")?.call_plain(&[])?.truthy()? {
        let err = error_value(o, "server is shutting down")?;
        err.set(c"code", text(o, "SERVER_SHUTTING_DOWN")?)?;
        return call(o.global()?.get(c"Promise")?, c"reject", &[err]);
    }
    let frame = fields(o, &[("owner", o), ("task", a[0])])?;
    let executor = function(frame, "enqueueTask", 2, 2, |ctx, a| {
        let o = ctx.get(c"owner")?;
        let t = ctx.get(c"task")?;
        let id = t.get(c"id")?;
        t.set(
            c"id",
            if id.truthy()? {
                id
            } else {
                call(d(o)?.get(c"crypto")?, c"randomUUID", &[])?
            },
        )?;
        t.set(c"ts", date_now(o)?)?;
        t.set(c"cancelled", flag(o, false)?)?;
        let interactive = t.get(c"priority")?.is_string("interactive")?;
        t.set(
            c"priority",
            text(
                o,
                if interactive {
                    "interactive"
                } else {
                    "background"
                },
            )?,
        )?;
        t.set(c"lane", lane(root(o)?, t)?)?;
        t.set(c"resolve", a[0])?;
        t.set(c"reject", a[1])?;
        let queue = q(o)?;
        let items = queue.get(c"queue")?;
        if interactive {
            let mut i = 0;
            while i < length(items)?
                && items
                    .element(i)?
                    .get(c"priority")?
                    .is_string("interactive")?
            {
                i += 1
            }
            call(items, c"splice", &[num(o, i.into())?, num(o, 0.)?, t])?;
        } else {
            push(items, t)?;
        }
        let task = pick(t, &[c"id", c"type", c"priority", c"lane", c"meta"])?;
        call(
            queue,
            c"broadcast",
            &[fields(
                o,
                &[
                    ("type", text(o, "aux_event")?),
                    ("status", text(o, "queued")?),
                    ("task", task),
                    ("queueDepth", items.get(c"length")?),
                ],
            )?],
        )?;
        call(
            o.get(c"logger")?,
            c"log",
            &[text(
                o,
                &format!(
                    "[multicc/aux] Enqueued {} [{}/{}] (queue: {}, running: {})",
                    s(t.get(c"type")?)?,
                    s(t.get(c"priority")?)?,
                    s(t.get(c"lane")?)?,
                    length(items)?,
                    length(queue.get(c"running")?)?
                ),
            )?],
        )?;
        call(queue, c"pump", &[])?;
        undef(o)
    })?;
    o.global()?.get(c"Promise")?.construct(&[executor])
}
fn cancel<'a>(o: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let id = a[0];
    let queue = q(o)?;
    for (key, pending) in [(c"queue", true), (c"running", false)] {
        let list = queue.get(key)?;
        for i in 0..length(list)? {
            let t = list.element(i)?;
            if !t.get(c"id")?.equals(id)? {
                continue;
            }
            if pending {
                call(list, c"splice", &[num(o, i.into())?, num(o, 1.)?])?;
                call(
                    t,
                    c"reject",
                    &[fields(o, &[("cancelled", flag(o, true)?)])?],
                )?;
            } else {
                t.set(c"cancelled", flag(o, true)?)?;
            }
            call(
                queue,
                c"broadcast",
                &[fields(
                    o,
                    &[
                        ("type", text(o, "aux_event")?),
                        ("status", text(o, "cancelled")?),
                        ("task", fields(o, &[("id", id)])?),
                    ],
                )?],
            )?;
            let line = if pending {
                format!("[multicc/aux] Cancelled queued task {}", s(id)?)
            } else {
                format!(
                    "[multicc/aux] Marked in-flight task {} as cancelled",
                    s(id)?
                )
            };
            call(o.get(c"logger")?, c"log", &[text(o, &line)?])?;
            return undef(o);
        }
    }
    undef(o)
}
fn pending<'a>(o: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let id = a[0];
    let queue = q(o)?;
    if id.truthy()? {
        for k in [c"running", c"queue"] {
            let v = queue.get(k)?;
            for i in 0..length(v)? {
                if for_session(v.element(i)?, id)? {
                    return flag(o, true);
                }
            }
        }
    }
    flag(o, false)
}
fn cancel_classify<'a>(o: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let id = a[0];
    let queue = q(o)?;
    let mut n = 0;
    if id.truthy()? {
        for (k, running) in [(c"queue", false), (c"running", true)] {
            list(queue.get(k)?)?.for_each(|t| {
                if t.optional(c"type")?.is_string("intent_classify")?
                    && for_session(t, id)?
                    && (!running || !t.get(c"cancelled")?.truthy()?)
                {
                    call(queue, c"cancel", &[t.get(c"id")?])?;
                    n += 1;
                }
                Ok(())
            })?;
        }
    }
    num(o, n.into())
}
fn status<'a>(o: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let queue = q(o)?;
    let p = root(o)?;
    let run = queue.get(c"running")?;
    let items = queue.get(c"queue")?;
    let briefs = array(o)?;
    let mut active_serial = 0u32;
    let mut pending_serial = 0u32;
    run.for_each(|t| {
        let lane = lane(p, t)?;
        if lane.is_string("serial")? {
            active_serial += 1;
        }
        push(
            briefs,
            fields(
                o,
                &[
                    ("id", t.get(c"id")?),
                    ("type", t.get(c"type")?),
                    ("lane", lane),
                ],
            )?,
        )
    })?;
    items.for_each(|t| {
        if lane(p, t)?.is_string("serial")? {
            pending_serial += 1;
        }
        Ok(())
    })?;
    let cap = queue.get(c"concurrency")?;
    let brief = |cap, active: u32, pending: u32| {
        fields(
            o,
            &[
                ("concurrency", cap),
                ("active", num(o, active.into())?),
                ("queueDepth", num(o, pending.into())?),
            ],
        )
    };
    let lanes = fields(
        o,
        &[
            ("serial", brief(num(o, 1.)?, active_serial, pending_serial)?),
            (
                "pool",
                brief(
                    cap,
                    length(run)? - active_serial,
                    length(items)? - pending_serial,
                )?,
            ),
        ],
    )?;
    fields(
        o,
        &[
            ("processing", flag(o, length(run)? > 0)?),
            ("queueDepth", items.get(c"length")?),
            ("currentTask", or(briefs.element(0)?, null(o)?)?),
            ("active", run.get(c"length")?),
            ("capacity", add_number(cap, 1.)?),
            ("concurrency", cap),
            ("running", briefs),
            ("lanes", lanes),
            ("totalProcessed", queue.get(c"totalProcessed")?),
            ("lastTaskTime", queue.get(c"lastTaskTime")?),
            ("health", spread(queue.get(c"health")?)?),
        ],
    )
}
fn attach<'a>(o: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let clients = q(o)?.get(c"clients")?;
    let client = a[0];
    call(clients, c"add", &[client])?;
    let cleanup = function(
        fields(o, &[("clients", clients), ("client", client)])?,
        "cleanup",
        0,
        0,
        |v, _| {
            delete(v.get(c"clients")?, v.get(c"client")?)?;
            undef(v)
        },
    )?;
    for (key, event) in [(c"once", "close"), (c"on", "error")] {
        if callable(client.get(key)?)? {
            call(client, key, &[text(o, event)?, cleanup])?;
        }
    }
    Ok(cleanup)
}
pub(super) fn build(o: L<'_>) -> Result<L<'_>> {
    let h = fields(
        o,
        &[
            ("consecutiveFails", num(o, 0.)?),
            ("unhealthy", flag(o, false)?),
            ("retryable", flag(o, true)?),
            ("category", null(o)?),
            ("action", null(o)?),
            ("retryAt", null(o)?),
            ("lastFailAt", null(o)?),
            ("lastFailMsg", text(o, "")?),
            ("sinceAt", null(o)?),
        ],
    )?;
    let queue = fields(
        o,
        &[
            ("queue", array(o)?),
            ("running", array(o)?),
            ("concurrency", super::concurrency(o.get(c"env")?)?),
            ("totalProcessed", num(o, 0.)?),
            ("lastTaskTime", null(o)?),
            ("health", h),
            ("clients", set(o)?),
        ],
    )?;
    o.set(c"queue", queue)?;
    for (key, current) in [("processing", false), ("currentTask", true)] {
        let getter = function(queue, "get", 0, 0, move |q, _| {
            let r = q.get(c"running")?;
            if current {
                or(r.element(0)?, null(q)?)
            } else {
                flag(q, length(r)? > 0)
            }
        })?;
        call(
            o.global()?.get(c"Object")?,
            c"defineProperty",
            &[
                queue,
                text(o, key)?,
                fields(
                    o,
                    &[
                        ("get", getter),
                        ("enumerable", flag(o, true)?),
                        ("configurable", flag(o, true)?),
                    ],
                )?,
            ],
        )?;
    }
    queue.spread_from(methods(
        o,
        &[
            ("attachClient", 1, attach),
            ("init", 0, super::init),
            ("enqueue", 1, enqueue),
            ("cancel", 1, cancel),
            ("hasPendingFor", 1, pending),
            ("cancelClassifyFor", 1, cancel_classify),
            ("canStart", 1, |o, a| flag(o, can(o, a[0])?)),
            ("pump", 0, pump),
            ("runSlot", 1, slot::run),
            ("resolveHttpTarget", 0, super::resolve_target),
            ("execute", 1, slot::execute),
            ("executeHttp", 2, slot::http),
            ("broadcast", 1, |o, a| {
                d(o)?
                    .get(c"broadcast")?
                    .call_plain(&[q(o)?.get(c"clients")?, a[0]])?;
                undef(o)
            }),
            ("getStatus", 0, status),
            ("recordFail", 2, health::fail),
            ("recordSuccess", 0, health::success),
            ("broadcastHealth", 0, health::broadcast),
            ("isUnhealthy", 0, |o, _| {
                flag(o, q(o)?.get(c"health")?.optional(c"unhealthy")?.truthy()?)
            }),
        ],
    )?)?;
    Ok(queue)
}

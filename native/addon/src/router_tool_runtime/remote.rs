//! One event stream per paired machine. Persist terminal receipts before
//! acknowledging the peer or dropping the operation from its watch.
use super::*;

fn stop_watch<'a>(p: L<'a>, entry: L<'a>) -> Result<()> {
    let cm = p.get(c"cm")?;
    let id = entry.get(c"watchId")?;
    if cm.truthy()? && !id.nullish()? {
        p.catch(|| call(cm, c"watchStop", &[id]))?;
    }
    Ok(())
}
pub(super) fn clear_watches(p: L<'_>) -> Result<()> {
    let watches = p.get(c"watches")?;
    call(watches, c"values", &[])?.for_each(|entry| {
        let timer = entry.get(c"stopTimer")?;
        if timer.truthy()? {
            p.get(c"options")?
                .get(c"clearTimeoutFn")?
                .call_plain(&[timer])?;
        }
        stop_watch(p, entry)
    })?;
    clear(watches)?;
    clear(p.get(c"listeners")?)
}

pub(super) fn release<'a>(p: L<'a>, machine: L<'a>, op: L<'a>) -> Result<()> {
    let watches = p.get(c"watches")?;
    let entry = get(watches, machine)?;
    if !entry.truthy()? {
        return Ok(());
    }
    let ops = entry.get(c"ops")?;
    delete(ops, op)?;
    if size(ops)? > 0. || entry.get(c"stopTimer")?.truthy()? {
        return Ok(());
    }
    let state = fields(p, &[("runtime", p), ("entry", entry), ("machine", machine)])?;
    let stop = function(state, "releaseIdleWatch", 0, 0, |st, _| {
        let p = rt(st)?;
        let entry = st.get(c"entry")?;
        entry.set(c"stopTimer", null(st)?)?;
        let watches = p.get(c"watches")?;
        let machine = st.get(c"machine")?;
        if size(entry.get(c"ops")?)? == 0. && get(watches, machine)?.equals(entry)? {
            delete(watches, machine)?;
            stop_watch(p, entry)?;
        }
        undef(st)
    })?;
    let timer = p
        .get(c"options")?
        .get(c"setTimeoutFn")?
        .call_plain(&[stop, num(p, 15000.)?])?;
    entry.set(c"stopTimer", timer)?;
    if callable(timer.optional(c"unref")?)? {
        call(timer, c"unref", &[])?;
    }
    Ok(())
}

pub(super) fn settle<'a>(p: L<'a>, machine: L<'a>, payload: L<'a>) -> Result<L<'a>> {
    async_result(p, || {
        if !object(payload)? {
            return undef(p);
        }
        let raw = payload.get(c"operationId")?;
        if raw.kind()? != sys::ValueType::napi_string {
            return undef(p);
        }
        let op = trimmed(raw)?;
        if !op.truthy()? {
            return undef(p);
        }
        let state = fields(
            p,
            &[
                ("runtime", p),
                ("machine", machine),
                ("op", op),
                ("payload", payload),
            ],
        )?;
        let operations = p.get(c"options")?.get(c"operations")?;
        then(call(operations, c"get", &[op])?, state, |st, a| {
            let operation = a[0];
            let payload = st.get(c"payload")?;
            let op = st.get(c"op")?;
            let machine = st.get(c"machine")?;
            let p = rt(st)?;
            let spec = operation.optional(c"spec")?;
            if !operation.optional(c"kind")?.is_string("dispatch")?
                || !spec.optional(c"remoteMachineId")?.equals(machine)?
            {
                return undef(st);
            }
            let status = string(fallback(payload.get(c"status")?, "failed".into())?)?;
            if !term(status)? {
                return undef(st);
            }
            let raw_result = payload.get(c"result")?;
            let result = if object(raw_result)? {
                spread(raw_result)?
            } else {
                obj(st)?
            };
            result.set(c"status", status)?;
            result.set(
                c"sessionName",
                or(spec.get(c"chatId")?, or(spec.get(c"targetId")?, op)?)?,
            )?;
            let last = payload.get(c"lastError")?;
            if last.truthy()? && !result.get(c"error")?.truthy()? {
                result.set(c"error", string(last)?)?;
            }
            let resettle =
                term(operation.get(c"status")?)? || payload.get(c"resettle")?.is_true()?;
            let options = if resettle {
                fields(st, &[("resettle", flag(st, true)?)])?
            } else {
                undef(st)?
            };
            let completed = async_result(st, || {
                p.get(c"options")?
                    .get(c"completeDispatch")?
                    .call_plain(&[op, result, options])
            })?;
            let saved = recover(completed, st, |st, a| {
                if a[0].optional(c"code")?.is_string("OPERATION_CONFLICT")? {
                    undef(st)
                } else {
                    Err(a[0].throw_error())
                }
            })?;
            then(saved, st, |st, _| {
                let p = rt(st)?;
                let machine = st.get(c"machine")?;
                let op = st.get(c"op")?;
                release(p, machine, op)?;
                let cm = p.get(c"cm")?;
                if cm.truthy()? {
                    let seq = st.get(c"payload")?.get(c"settle")?;
                    let n = or(seq, num(st, 1.)?)?.explicit_number()?.max(1.);
                    let ack = fields(st, &[("operationId", op), ("settle", num(st, n)?)])?;
                    ignored(st, || {
                        call(
                            cm,
                            c"requestJson",
                            &[
                                machine,
                                text(st, "POST")?,
                                text(st, "/api/cross-machine/receipts/ack")?,
                                ack,
                            ],
                        )
                    })?;
                }
                undef(st)
            })
        })
    })
}

fn event<'a>(state: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let p = rt(state)?;
    if object(a[0])? && a[0].instance_of(p.global()?.get(c"Error")?)? {
        return flag(p, true);
    }
    let raw = if a[1].undefined()? { a[0] } else { a[1] };
    let parsed = if raw.kind()? == sys::ValueType::napi_string {
        let Some(parsed) = p.catch(|| parse(raw))? else {
            return flag(p, true);
        };
        parsed
    } else {
        raw
    };
    if !object(parsed)? {
        return flag(p, true);
    }
    let data = parsed.get(c"data")?;
    let kind = parsed.get(c"event")?;
    if kind.is_string("progress")? {
        let op = data.optional(c"operationId")?;
        if op.truthy()? {
            let listeners = get(p.get(c"listeners")?, op)?;
            if listeners.truthy()? {
                listeners.for_each(|f| {
                    p.catch(|| f.call_plain(&[data.get(c"progress")?]))?;
                    Ok(())
                })?;
            }
        }
    } else if kind.is_string("receipt")? {
        ignored(p, || settle(p, state.get(c"machine")?, data))?;
    }
    flag(p, true)
}
fn watch<'a>(p: L<'a>, machine: L<'a>, op: L<'a>) -> Result<()> {
    let cm = p.get(c"cm")?;
    if !cm.truthy()? || !machine.truthy()? {
        return Ok(());
    }
    let watches = p.get(c"watches")?;
    let mut entry = get(watches, machine)?;
    if !entry.truthy()? {
        let st = fields(p, &[("runtime", p), ("machine", machine)])?;
        let id = call(
            cm,
            c"watchStart",
            &[machine, function(st, "remoteEvent", 2, 2, event)?],
        )?;
        entry = fields(
            p,
            &[("watchId", id), ("ops", set(p)?), ("stopTimer", null(p)?)],
        )?;
        put(watches, machine, entry)?;
    } else {
        let timer = entry.get(c"stopTimer")?;
        if timer.truthy()? {
            p.get(c"options")?
                .get(c"clearTimeoutFn")?
                .call_plain(&[timer])?;
            entry.set(c"stopTimer", null(p)?)?;
        }
    }
    if op.truthy()? {
        call(entry.get(c"ops")?, c"add", &[op])?;
    }
    Ok(())
}
pub(super) fn recover_dispatch<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let op = a[0].optional(c"id")?;
    let machine = a[0].optional(c"spec")?.optional(c"remoteMachineId")?;
    if !machine.truthy()? || !op.truthy()? {
        return undef(p);
    }
    watch(p, machine, op)?;
    let cm = p.get(c"cm")?;
    if cm.truthy()? {
        let path = path_id(p, "/api/cross-machine/dispatches/", op, "")?;
        let state = fields(p, &[("runtime", p), ("machine", machine)])?;
        ignored(p, || {
            then(
                call(
                    cm,
                    c"requestJson",
                    &[machine, text(p, "GET")?, path, null(p)?],
                )?,
                state,
                |st, a| {
                    let dispatch = a[0].optional(c"data")?.optional(c"dispatch")?;
                    if a[0].optional(c"status")?.is_number(200.)?
                        && dispatch.optional(c"terminal")?.truthy()?
                    {
                        settle(rt(st)?, st.get(c"machine")?, dispatch)
                    } else {
                        undef(st)
                    }
                },
            )
        })?;
    }
    undef(p)
}

pub(super) fn subscribe<'a>(j: L<'a>, admitted: L<'a>) -> Result<L<'a>> {
    let progress = j.get(c"options")?.get(c"onProgress")?;
    let noop_fn = function(j, "noop", 0, 0, noop)?;
    let progress = if callable(progress)? {
        progress
    } else {
        noop_fn
    };
    let op = admitted.get(c"operationId")?;
    if !admitted.get(c"remoteMachineId")?.truthy()? {
        let spec = fields(
            j,
            &[
                ("operationId", op),
                ("targetSessionId", admitted.get(c"targetSessionId")?),
                ("onProgress", progress),
            ],
        )?;
        return or(port(j, c"subscribeDispatchProgress", &[spec])?, noop_fn);
    }
    let listeners = rt(j)?.get(c"listeners")?;
    let mut group = get(listeners, op)?;
    if !group.truthy()? {
        group = set(j)?;
        put(listeners, op, group)?;
    }
    call(group, c"add", &[progress])?;
    let sub = fields(
        j,
        &[
            ("group", group),
            ("op", op),
            ("fn", progress),
            ("listeners", listeners),
        ],
    )?;
    function(sub, "unsubscribe", 0, 0, |sub, _| {
        let group = sub.get(c"group")?;
        delete(group, sub.get(c"fn")?)?;
        if size(group)? == 0. {
            delete(sub.get(c"listeners")?, sub.get(c"op")?)?;
        }
        undef(sub)
    })
}

pub(super) fn is_remote(j: L<'_>) -> Result<L<'_>> {
    let machine = trimmed(args(j)?.get(c"machine_id")?)?;
    if !machine.truthy()? {
        return flag(j, false);
    }
    let cm = rt(j)?.get(c"cm")?;
    if !cm.truthy()? {
        return flag(j, true);
    }
    let req = async_result(cm, || call(cm, c"listMachines", &[]))?;
    let res = recover(req, j, noop)?;
    then(res, machine, |machine, a| {
        let self_id = a[0].optional(c"data")?.optional(c"self")?.optional(c"id")?;
        flag(machine, !self_id.truthy()? || !machine.equals(self_id)?)
    })
}
fn remote_error<T>(
    p: L<'_>,
    res: L<'_>,
    code: &str,
    message: &str,
    default_status: i32,
) -> Result<T> {
    let data = res.optional(c"data")?;
    let code = s(fallback(data.optional(c"code")?, code.into())?)?;
    let message = s(fallback(data.optional(c"error")?, message.into())?)?;
    let status = or(res.optional(c"status")?, num(p, default_status.into())?)?.number()? as i32;
    fail(p, &code, &message, status)
}
fn list_or_empty(v: L<'_>) -> Result<L<'_>> {
    if v.is_array()? {
        Ok(v)
    } else {
        array(v)
    }
}
pub(super) fn machines(j: L<'_>) -> Result<L<'_>> {
    allowed(j, &["machine_id"])?;
    let p = rt(j)?;
    let cm = p.get(c"cm")?;
    if !cm.truthy()? {
        return fail(
            p,
            "machines_unavailable",
            "multi-machine runtime is not configured on this host",
            503,
        );
    }
    let mid = trimmed(args(j)?.get(c"machine_id")?)?;
    if !mid.truthy()? {
        return then(call(cm, c"listMachines", &[])?, j, |j, a| {
            let res = a[0];
            let data = res.optional(c"data")?;
            if !res.truthy()? || res.get(c"status")?.number()? >= 400. {
                return remote_error(
                    rt(j)?,
                    res,
                    "machines_list_failed",
                    "failed to list machines",
                    500,
                );
            }
            ok_fields(
                j,
                &[
                    ("self", absent(data.optional(c"self")?)?),
                    ("machines", list_or_empty(data.optional(c"machines")?)?),
                ],
            )
        });
    }
    let machine = id(p, mid, "machine_id")?;
    j.set(c"machine", machine)?;
    let req = call(
        cm,
        c"requestJson",
        &[
            machine,
            text(j, "GET")?,
            text(j, "/api/cross-machine/targets")?,
            null(j)?,
        ],
    )?;
    then(req, j, |j, a| {
        let mid = j.get(c"machine")?;
        let res = a[0];
        let data = res.optional(c"data")?;
        if !res.truthy()? || res.get(c"status")?.number()? >= 400. {
            return remote_error(
                rt(j)?,
                res,
                "remote_targets_failed",
                &format!("failed to list targets on machine {}", s(mid)?),
                502,
            );
        }
        let peer = res.optional(c"peer")?;
        ok_fields(
            j,
            &[
                ("machine_id", or(peer.optional(c"id")?, mid)?),
                ("machine_name", or(peer.optional(c"name")?, mid)?),
                (
                    "directories",
                    list_or_empty(data.optional(c"directories")?)?,
                ),
                ("sessions", list_or_empty(data.optional(c"sessions")?)?),
            ],
        )
    })
}

fn new_task<'a>(j: L<'a>, input: L<'a>, machine: L<'a>) -> Result<(L<'a>, L<'a>)> {
    let p = rt(j)?;
    if !object(input)? || input.is_array()? {
        return invalid(p, "new_task must be an object");
    }
    allow(
        p,
        input,
        &["title", "dir_id", "cli", "model", "provider", "effort"],
    )?;
    let title = clean(p, input.get(c"title")?, "new_task.title", 120)?;
    let task = fields(j, &[("title", title)])?;
    let dir = input.get(c"dir_id")?;
    let dir = if dir.nullish()? {
        text(j, "")?
    } else {
        id(p, dir, "new_task.dir_id")?
    };
    if dir.truthy()? {
        task.set(c"dirId", dir)?;
    }
    for (key, name) in [
        (c"cli", "cli"),
        (c"model", "model"),
        (c"provider", "provider"),
        (c"effort", "effort"),
    ] {
        let value = input.get(key)?;
        if value.truthy()? {
            task.set(key, clean(p, value, &format!("new_task.{name}"), 256)?)?;
        }
    }
    Ok((
        task,
        cat(
            j,
            &[machine, text(j, ":new_task:")?, dir, text(j, ":")?, title],
        )?,
    ))
}
pub(super) fn admit(j: L<'_>) -> Result<L<'_>> {
    let p = rt(j)?;
    let cm = p.get(c"cm")?;
    if !cm.truthy()? {
        return fail(
            p,
            "machines_unavailable",
            "multi-machine dispatch is not configured on this host",
            503,
        );
    }
    let a = args(j)?;
    let machine = id(p, a.get(c"machine_id")?, "machine_id")?;
    let msg = clean(p, a.get(c"message")?, "message", MAX_MESSAGE)?;
    let target = a.get(c"target_session_id")?;
    let input = a.get(c"new_task")?;
    if target.undefined()? == input.undefined()? {
        return invalid(p, "pass either target_session_id or new_task (not both)");
    }
    let sid = caller(j)?;
    let caller = get(opts(j)?.get(c"records")?, sid)?;
    let label = or(
        caller.optional(c"label")?,
        or(caller.optional(c"name")?, fallback(sid, "master".into())?)?,
    )?;
    let req = fields(
        j,
        &[
            ("mode", j.get(c"mode")?),
            (
                "allowTerminal",
                flag(j, a.get(c"allow_terminal")?.is_true()?)?,
            ),
            ("message", msg),
            ("masterSessionId", sid),
            ("masterLabel", label),
        ],
    )?;
    let key = if target.undefined()? {
        let (task, key) = new_task(j, input, machine)?;
        req.set(c"newTask", task)?;
        key
    } else {
        let target = id(p, target, "target_session_id")?;
        req.set(c"targetSessionId", target)?;
        cat(j, &[machine, text(j, ":")?, target])?
    };
    let identity = admission::identity(j, key, msg)?;
    let op = cat(
        j,
        &[
            text(j, "op_")?,
            stable(
                p,
                &[
                    text(j, "dispatch-remote")?,
                    j.get(c"tool")?,
                    sid,
                    machine,
                    key,
                    identity,
                ],
            )?,
        ],
    )?;
    req.set(c"operationId", op)?;
    req.set(c"idempotencyKey", identity)?;
    j.set(c"machine", machine)?;
    j.set(c"remoteRequest", req)?;
    let work = call(
        cm,
        c"requestJson",
        &[
            machine,
            text(j, "POST")?,
            text(j, "/api/cross-machine/dispatches")?,
            req,
        ],
    )?;
    then(work, j, admitted_on_peer)
}
fn admitted_on_peer<'a>(j: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let res = a[0];
    let data = res.optional(c"data")?;
    let machine = j.get(c"machine")?;
    if !res.truthy()?
        || res.get(c"status")?.number()? >= 400.
        || !data.optional(c"ok")?.is_true()?
    {
        return remote_error(
            rt(j)?,
            res,
            "remote_dispatch_failed",
            &format!("remote dispatch to {} failed", s(machine)?),
            502,
        );
    }
    let req = j.get(c"remoteRequest")?;
    let mode = j.get(c"mode")?;
    let name = or(res.optional(c"peer")?.optional(c"name")?, machine)?;
    let target = or(
        data.get(c"targetSessionId")?,
        or(
            req.get(c"targetSessionId")?,
            data.get(c"executionSessionId")?,
        )?,
    )?;
    let chat = or(data.get(c"executionSessionId")?, target)?;
    let op = req.get(c"operationId")?;
    let sid = caller(j)?;
    let one_way = mode.is_string("none")?;
    let spec = fields(
        j,
        &[
            ("targetId", target),
            (
                "targetLabel",
                fallback(data.get(c"targetLabel")?, "".into())?,
            ),
            ("chatId", chat),
            ("message", req.get(c"message")?),
            ("replyTo", if one_way { null(j)? } else { sid }),
            ("gateway", flag(j, false)?),
            ("oneWay", flag(j, one_way)?),
            ("resultMode", mode),
            ("taskId", absent(data.get(c"taskId")?)?),
            ("remoteMachineId", machine),
            ("remoteMachineName", name),
            ("remoteOperationId", or(data.get(c"operationId")?, op)?),
        ],
    )?;
    let local = fields(
        j,
        &[
            ("ownerSessionId", sid),
            ("resultSessionId", sid),
            ("idempotencyKey", req.get(c"idempotencyKey")?),
            ("operationId", op),
            ("spec", spec),
        ],
    )?;
    j.set(c"peerDispatch", data)?;
    j.set(c"remoteSpec", spec)?;
    then(ops(j, c"admitDispatch", &[local])?, j, |j, a| {
        let admission = a[0];
        let data = j.get(c"peerDispatch")?;
        let spec = j.get(c"remoteSpec")?;
        let op = admission.get(c"id")?;
        let machine = spec.get(c"remoteMachineId")?;
        if !spec.get(c"oneWay")?.is_true()? {
            watch(rt(j)?, machine, op)?;
        }
        ok_fields(
            j,
            &[
                ("operationId", op),
                ("remoteOperationId", or(data.get(c"operationId")?, op)?),
                ("remoteMachineId", machine),
                ("remoteMachineName", spec.get(c"remoteMachineName")?),
                (
                    "status",
                    or(
                        data.get(c"status")?,
                        fallback(admission.get(c"status")?, "admitted".into())?,
                    )?,
                ),
                ("targetSessionId", spec.get(c"targetId")?),
                ("chatId", spec.get(c"chatId")?),
                ("taskId", spec.get(c"taskId")?),
                (
                    "duplicate",
                    flag(
                        j,
                        admission.get(c"idempotent")?.is_true()?
                            || data.get(c"duplicate")?.is_true()?,
                    )?,
                ),
                ("queue", absent(data.get(c"queue")?)?),
                (
                    "idempotencyKey",
                    j.get(c"remoteRequest")?.get(c"idempotencyKey")?,
                ),
            ],
        )
    })
}

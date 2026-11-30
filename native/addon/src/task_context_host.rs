//! Attach task identity before history writes and keep projection after their settlement.
use crate::host_api::*;
use napi_derive::napi;
use std::ffi::CStr;
#[path = "task_context_commander.rs"]
mod commander;

fn dep<'a>(s: L<'a>, key: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    s.get(c"deps")?.get(key)?.call_plain(args)
}
fn clock(s: L<'_>) -> Result<L<'_>> {
    call(s.global()?.get(c"Date")?, c"now", &[])
}
fn or<'a>(v: L<'a>, fallback: L<'a>) -> Result<L<'a>> {
    Ok(if v.truthy()? { v } else { fallback })
}
fn begin<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let state = a[0];
    let request = default_object(a[1])?;
    let options = default_object(a[2])?;
    let previous = or(state.optional(c"_currentTaskId")?, null(s)?)?;
    let detached = options.get(c"detach")?.is_true()?;
    let requested = request.get(c"id")?;
    let generated = !detached
        && !requested.truthy()?
        && (options.get(c"provisional")?.is_true()? || !previous.truthy()?);
    let id = if detached {
        null(s)?
    } else if requested.truthy()? {
        requested
    } else if !generated && previous.truthy()? {
        previous
    } else {
        let uuid = string(dep(s, c"randomUUID", &[])?)?;
        call(
            text(s, "tsk_")?,
            c"concat",
            &[call(uuid, c"replaceAll", &[text(s, "-")?, text(s, "")?])?],
        )?
    };
    let changed = detached
        || generated
        || (requested.truthy()?
            && (request.get(c"start")?.is_true()? || !requested.equals(previous)?));
    if state.truthy()? {
        state.set(c"_currentTaskId", id)?;
    }
    fields(
        s,
        &[
            ("taskId", id),
            ("boundaryChanged", flag(s, changed)?),
            ("detached", flag(s, detached)?),
        ],
    )
}
fn dispatch_spec<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let d = default_object(a[0])?;
    let start = d.get(c"taskStart")?.is_true()?;
    let result = fields(
        s,
        &[
            ("taskId", or(d.get(c"taskId")?, null(s)?)?),
            ("taskStart", flag(s, start)?),
            ("taskSource", or(d.get(c"taskSource")?, null(s)?)?),
            (
                "taskText",
                if start {
                    string(or(d.get(c"taskText")?, text(s, "")?)?)?
                } else {
                    null(s)?
                },
            ),
            ("resultMode", or(d.get(c"resultMode")?, null(s)?)?),
        ],
    )?;
    if d.get(c"taskShellReceiptId")?.truthy()? {
        for key in [c"taskShellReceiptId", c"clientMsgId", c"receivedAt"] {
            result.set(key, d.get(key)?)?;
        }
    }
    Ok(result)
}
fn metadata<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let r = default_object(a[0])?;
    let u = undef(s)?;
    let start = r.get(c"start")?;
    let detached = default_object(a[2])?.get(c"detached")?.is_true()?;
    fields(
        s,
        &[
            ("taskId", or(a[1], u)?),
            ("taskStart", or(start, u)?),
            ("taskSource", or(r.get(c"source")?, u)?),
            (
                "taskText",
                if start.truthy()? { r.get(c"text")? } else { u },
            ),
            ("taskDetached", if detached { flag(s, true)? } else { u }),
        ],
    )
}
fn append<'a>(s: L<'a>, id: L<'a>, message: L<'a>) -> Result<L<'a>> {
    async_result(s, || {
        let state = dep(s, c"getState", &[id])?;
        if !message.get(c"taskId")?.truthy()? && state.optional(c"_currentTaskId")?.truthy()? {
            message.set(c"taskId", state.get(c"_currentTaskId")?)?;
        }
        let saved = dep(s, c"append", &[id, message])?;
        then(
            saved,
            fields(s, &[("host", s), ("id", id), ("message", message)])?,
            |ctx, a| {
                let projected = ctx.catch(|| {
                    let board = dep(ctx.get(c"host")?, c"getTaskBoard", &[])?;
                    if a[0].truthy()? && board.optional(c"onMessagePersisted")?.truthy()? {
                        call(
                            board,
                            c"onMessagePersisted",
                            &[ctx.get(c"id")?, ctx.get(c"message")?],
                        )?;
                    }
                    Ok(())
                })?;
                if projected.is_none() {
                    ctx.catch(|| {
                        call(
                            ctx.global()?.get(c"console")?,
                            c"warn",
                            &[text(
                                ctx,
                                "[multicc/task-context] message projection failed after append",
                            )?],
                        )
                    })?;
                }
                Ok(a[0])
            },
        )
    })
}
fn broadcast<'a>(s: L<'a>, id: L<'a>, payload: L<'a>) -> Result<L<'a>> {
    let state = dep(s, c"getState", &[id])?;
    if state.truthy()? {
        let event = s.get(c"ports")?.get(c"scope")?.call_plain(&[payload])?;
        let id_task = state.get(c"_currentTaskId")?;
        let scoped = if id_task.truthy()? && event.optional(c"taskId")?.nullish()? {
            let out = spread(event)?;
            out.set(c"taskId", id_task)?;
            out
        } else {
            event
        };
        dep(s, c"emitSession", &[id, scoped])?;
    }
    undef(s)
}
fn record_goal<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let id = a[3].optional(c"_currentTaskId")?;
    if a[0].truthy()? && id.truthy()? {
        let board = dep(s, c"getTaskBoard", &[])?;
        if !board.nullish()? {
            let run = if a[4].is_string("A")? {
                text(s, "running")?
            } else {
                dep(s, c"classifyDisplay", &[or(a[4], text(s, "P")?)?])?.get(c"cardStatus")?
            };
            call(
                board,
                c"onClassifyGoal",
                &[
                    a[0],
                    a[1],
                    a[2],
                    fields(
                        s,
                        &[
                            (
                                "currentUserText",
                                or(a[3].get(c"currentUserText")?, text(s, "")?)?,
                            ),
                            ("taskId", id),
                            ("runState", run),
                        ],
                    )?,
                ],
            )?;
        }
    }
    undef(s)
}
fn shells(s: L<'_>) -> Result<L<'_>> {
    let factory = s.get(c"deps")?.get(c"getTaskShells")?;
    if factory.undefined()? {
        null(s)
    } else {
        factory.call_plain(&[])
    }
}
fn deliver<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(s, || {
        let id = a[0];
        let opts = default_object(a[2])?;
        if !dep(s, c"getRecord", &[id])?.truthy()? {
            return fields(
                s,
                &[
                    ("ok", flag(s, false)?),
                    ("code", text(s, "session_not_found")?),
                ],
            );
        }
        let deps = s.get(c"deps")?;
        let ports = s.get(c"ports")?;
        let requested = opts.get(c"unattended")?;
        if requested.truthy()? {
            if callable(deps.get(c"armUnattended")?)? {
                s.catch(|| dep(s, c"armUnattended", &[id, requested, a[1]]))?;
            }
        } else if callable(deps.get(c"noteUnattendedUserMessage")?)?
            && ![
                c"unattendedSystem",
                c"system",
                c"originTrigger",
                c"originContinue",
            ]
            .iter()
            .map(|k| opts.get(k)?.is_true())
            .collect::<Result<Vec<_>>>()?
            .contains(&true)
        {
            let txt = if a[1].kind()? == sys::ValueType::napi_string {
                a[1]
            } else {
                text(s, "")?
            };
            if !call(
                call(txt, c"trimStart", &[])?,
                c"startsWith",
                &[ports.get(c"prefix")?],
            )?
            .truthy()?
            {
                let tag = s
                    .catch(|| ports.get(c"tag")?.call_plain(&[]))?
                    .unwrap_or(undef(s)?);
                if !tag.truthy()? || !call(txt, c"includes", &[tag])?.truthy()? {
                    s.catch(|| dep(s, c"noteUnattendedUserMessage", &[id]))?;
                }
            }
        }
        let raw = if a[1].nullish()? {
            text(s, "")?
        } else {
            string(a[1])?
        };
        let prefix = ports.get(c"prefix")?;
        let outbound = if opts.get(c"system")?.is_true()?
            && !call(call(raw, c"trimStart", &[])?, c"startsWith", &[prefix])?.truthy()?
        {
            call(prefix, c"concat", &[raw])?
        } else {
            raw
        };
        let sh = shells(s)?;
        let accepts = sh.optional(c"accepts")?;
        if !accepts.nullish()?
            && accepts.call(sh, &[id])?.truthy()?
            && !opts.get(c"taskShellReceiptId")?.truthy()?
            && !opts.get(c"originContinue")?.truthy()?
        {
            return call(sh, c"sendFromSession", &[id, outbound, opts]);
        }
        if !opts
            .get(c"receivedAt")?
            .number_value()?
            .is_some_and(f64::is_finite)
        {
            opts.set(c"receivedAt", clock(s)?)?;
        }
        then(dep(s, c"runTurn", &[id, outbound, opts])?, id, |id, a| {
            let out = fields(id, &[("handled", flag(id, false)?), ("chatId", id)])?;
            if object(a[0])? {
                out.spread_from(a[0])?;
            } else {
                let rejected = a[0].is_false()?;
                return fields(
                    id,
                    &[
                        ("ok", flag(id, !rejected)?),
                        (
                            "code",
                            if rejected {
                                text(id, "turn_rejected")?
                            } else {
                                undef(id)?
                            },
                        ),
                        ("handled", flag(id, false)?),
                        ("chatId", id),
                    ],
                );
            }
            Ok(out)
        })
    })
}

fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let input = default_object(a[0])?;
    let d = pick(
        input,
        &[
            c"getState",
            c"append",
            c"emitSession",
            c"getTaskBoard",
            c"containsDelivery",
            c"classifyDisplay",
            c"randomUUID",
            c"getRecord",
            c"runTurn",
            c"getTaskShells",
            c"armUnattended",
            c"noteUnattendedUserMessage",
        ],
    )?;
    for key in [
        c"getState",
        c"append",
        c"emitSession",
        c"getTaskBoard",
        c"containsDelivery",
        c"classifyDisplay",
        c"randomUUID",
        c"getRecord",
        c"runTurn",
    ] {
        if !callable(d.get(key)?)? {
            return Err(p.type_error(&format!(
                "[task-context-host] {} port required",
                key.to_string_lossy()
            )));
        }
    }
    let s = fields(p, &[("ports", p), ("deps", d)])?;
    let api = defaulted_methods(
        s,
        &[
            ("appendMessage", 2, 2, |s, a| append(s, a[0], a[1])),
            ("beginTurn", 1, 3, begin),
            ("broadcast", 2, 2, |s, a| broadcast(s, a[0], a[1])),
            ("continues", 3, 4, |s, a| {
                let at = if a[3].undefined()? { clock(s)? } else { a[3] };
                let prev = a[1];
                if a[2].truthy()? || !prev.truthy()? {
                    return flag(s, false);
                }
                flag(
                    s,
                    a[0].optional(c"_currentTaskId")?.truthy()?
                        || (!prev.get(c"phase")?.is_string("done")?
                            && prev.get(c"startedAt")?.truthy()?
                            && at.number()? - prev.get(c"startedAt")?.number()? < 600000.),
                )
            }),
            ("dispatchSpec", 0, 1, dispatch_spec),
            ("deliverSessionMessage", 2, 3, deliver),
            ("handleCommander", 1, 1, |s, a| {
                async_result(s, || {
                    then(commander::route(s, a)?, s, |s, a| {
                        flag(s, a[0].get(c"handled")?.is_true()?)
                    })
                })
            }),
            ("messageMetadata", 0, 3, metadata),
            ("recordCommanderRoute", 0, 1, commander::record),
            ("recordGoal", 4, 5, record_goal),
            ("routeCommanderMessage", 1, 1, commander::route),
            ("restore", 1, 1, |s, a| {
                if !a[0].is_array()? {
                    return null(s);
                }
                let pred = function(s, "taskCandidate", 1, 1, |s, v| {
                    flag(
                        s,
                        v[0].optional(c"taskDetached")?.is_true()?
                            || v[0].optional(c"taskId")?.truthy()?,
                    )
                })?;
                call(
                    s.get(c"ports")?.get(c"native")?,
                    c"chatRestoreTask",
                    &[call(a[0], c"findLast", &[pred])?],
                )
            }),
            ("turnOptions", 0, 1, |_, a| {
                pick(
                    default_object(a[0])?,
                    &[c"taskId", c"taskStart", c"taskSource", c"taskText"],
                )
            }),
        ],
    )?;
    s.get(c"ports")?
        .get(c"shellPorts")?
        .call_plain(&[api, d.get(c"getTaskShells")?])?;
    api.freeze()
}
#[napi]
pub fn task_context_host_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(defaulted_methods(
        L::new(&env, ports),
        &[("createTaskContextHost", 0, 1, create)],
    )?
    .raw())
}

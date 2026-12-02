//! Message admission runs routing after enqueue, observes memory rejection as
//! soon as it is known, and releases the queued message after both waits.
use crate::event_push_ports::util::*;
use napi_derive::napi;

fn cause<'a>(p: L<'a>, v: L<'a>) -> Result<L<'a>> {
    let raw = if object(v)? && v.instance_of(p.global()?.get(c"Error")?)? {
        v.get(c"message")?
    } else if v.kind()? == sys::ValueType::napi_string {
        v
    } else {
        return null(p);
    };
    if call(raw, c"trim", &[])?.truthy()? {
        p.get(c"sanitize")?.call_plain(&[raw])
    } else {
        null(p)
    }
}
fn emit<'a>(st: L<'a>, event: L<'a>) -> Result<()> {
    st.catch(|| st.get(c"emit")?.call_plain(&[event]))?;
    Ok(())
}
fn progress<'a>(
    st: L<'a>,
    state: &str,
    reason: Option<&str>,
    error: Option<L<'a>>,
) -> Result<L<'a>> {
    let event = fields(st, &[("state", text(st, state)?)])?;
    if let Some(reason) = reason {
        event.set(c"reason", text(st, reason)?)?
    }
    if let Some(err) = error {
        let root = cause(st, err)?;
        if root.truthy()? {
            event.set(c"rootCause", root)?
        }
    }
    Ok(event)
}
fn deliver_failed<'a>(st: L<'a>, err: L<'a>) -> Result<L<'a>> {
    emit(
        st,
        progress(st, "failed", Some("message_delivery_failed"), Some(err))?,
    )?;
    Err(err.throw_error())
}
fn after_memory<'a>(st: L<'a>, value: L<'a>) -> Result<L<'a>> {
    let err = value.optional(c"error")?;
    let event = if err.truthy()? {
        progress(st, "skipped", Some("memory_distill_failed"), Some(err))?
    } else if value.optional(c"skipped")?.truthy()? {
        progress(st, "skipped", Some("memory_distill_skipped"), None)?
    } else {
        progress(st, "ready", None, None)?
    };
    emit(st, event)?;
    let deliver = st.get(c"deliver")?.call_plain(&[]);
    let delivered = match deliver {
        Ok(v) => v,
        Err(e) => return deliver_failed(st, caught_value(st, e)?),
    };
    let handled = then(delivered, st, |st, a| {
        let result = a[0];
        if result.optional(c"ok")?.equals(flag(st, false)?)? {
            let code = result.get(c"code")?;
            let error = or(result.get(c"error")?, result.get(c"message")?)?;
            let event = progress(st, "failed", Some("message_delivery_rejected"), Some(error))?;
            if code.kind()? == sys::ValueType::napi_string && matches(code, "^[a-z0-9_]{1,64}$")? {
                event.set(c"code", code)?
            }
            emit(st, event)?;
        }
        Ok(result)
    })?;
    recover(handled, st, |st, a| deliver_failed(st, a[0]))
}
fn deliver<'a>(p: L<'a>, pending: L<'a>, emit_fn: L<'a>, deliver_fn: L<'a>) -> Result<L<'a>> {
    async_result(p, || {
        if !pending.truthy()? {
            return deliver_fn.call_plain(&[]);
        }
        let st = fields(
            p,
            &[
                ("sanitize", p.get(c"sanitize")?),
                ("emit", emit_fn),
                ("deliver", deliver_fn),
            ],
        )?;
        emit(
            st,
            progress(st, "waiting", Some("memory_distill_pending"), None)?,
        )?;
        let ok = function(st, "memorySettled", 1, 1, |st, a| after_memory(st, a[0]))?;
        let failed = function(st, "memoryRejected", 1, 1, |st, a| {
            after_memory(st, fields(st, &[("error", a[0])])?)
        })?;
        call(resolved(pending)?, c"then", &[ok, failed])
    })
}
fn routing(deps: L<'_>) -> Result<L<'_>> {
    let f = pick(deps, &[c"prepareTurn", c"broadcast"])?;
    if !callable(f.get(c"prepareTurn")?)? {
        return Err(f.type_error("[admission] prepareTurn is required"));
    }
    function(f, "prepareRoutingAdmission", 0, 1, |f, a| {
        let input = default_object(a[0])?;
        let args = pick(input, &[c"session", c"text", c"providers"])?;
        let Some(pending) = f.catch(|| f.get(c"prepareTurn")?.call_plain(&[args]))? else {
            return null(f);
        };
        if !pending.truthy()? {
            return null(f);
        }
        f.catch(|| {
            f.get(c"broadcast")?.call_plain(&[
                input.get(c"sessionId")?,
                fields(
                    f,
                    &[
                        ("type", text(f, "message_admission_progress")?),
                        ("stage", text(f, "auto_provider_routing")?),
                        ("state", text(f, "waiting")?),
                        ("reason", text(f, "auto_provider_routing_pending")?),
                        ("message", input.get(c"text")?),
                        ("clientMsgId", or(input.get(c"clientMsgId")?, null(f)?)?),
                        ("at", date_now(f)?),
                    ],
                )?,
            ])
        })?;
        let done = function(f, "settled", 0, 0, |f, _| undef(f))?;
        call(resolved(pending)?, c"then", &[done, done])
    })
}
fn finish_queue(f: L<'_>) -> Result<L<'_>> {
    let pending = f.get(c"memory")?;
    if !pending.truthy()? {
        return undef(f);
    }
    let notify = function(f, "memoryProgress", 1, 1, |f, a| {
        let broadcast = f.get(c"broadcast")?;
        if broadcast.nullish()? {
            return undef(f);
        }
        let frame = fields(
            f,
            &[
                ("type", text(f, "message_admission_progress")?),
                ("stage", text(f, "memory_distill")?),
                ("message", f.get(c"text")?),
                (
                    "clientMsgId",
                    or(f.get(c"opts")?.get(c"clientMsgId")?, null(f)?)?,
                ),
                ("at", date_now(f)?),
            ],
        )?;
        frame.spread_from(a[0])?;
        broadcast.call_plain(&[f.get(c"sessionId")?, frame])
    })?;
    deliver(
        f,
        pending,
        notify,
        function(f, "delivered", 0, 0, |f, _| undef(f))?,
    )
}
fn queued<'a>(p: L<'a>, deps: L<'a>) -> Result<L<'a>> {
    let f = pick(
        deps,
        &[c"prepareRouting", c"getPendingMemory", c"broadcast"],
    )?;
    f.set(c"sanitize", p.get(c"sanitize")?)?;
    function(f, "prepareQueuedTurn", 1, 1, |f, a| {
        async_result(f, || {
            let input = a[0];
            let opts = default_object(input.get(c"opts")?)?;
            if !opts.get(c"directUserInput")?.truthy()?
                || opts.get(c"taskShellControl")?.truthy()?
            {
                return undef(f);
            }
            let session = input.get(c"sessionId")?;
            let mut memory = undef(f)?;
            if !opts.get(c"taskShellReceiptId")?.truthy()? {
                let get = f.get(c"getPendingMemory")?;
                if !get.nullish()? {
                    memory = match get.call_plain(&[session]) {
                        Ok(v) => v,
                        Err(err) => resolved(fields(f, &[("error", caught_value(f, err)?)])?)?,
                    };
                }
            }
            if memory.truthy()? {
                memory = recover(memory, f, |f, a| fields(f, &[("error", a[0])]))?
            }
            let st = copy(
                f,
                &[
                    ("sessionId", session),
                    ("text", input.get(c"text")?),
                    ("opts", opts),
                    ("memory", memory),
                ],
            )?;
            let next = function(st, "routeSettled", 0, 0, |st, _| finish_queue(st))?;
            let Some(routed) = f.catch(|| {
                f.get(c"prepareRouting")?.call_plain(&[
                    session,
                    input.get(c"text")?,
                    opts.get(c"clientMsgId")?,
                ])
            })?
            else {
                return finish_queue(st);
            };
            call(resolved(routed)?, c"then", &[next, next])
        })
    })
}
#[napi]
pub fn admission_progress(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(methods(
        p,
        &[
            ("admissionRootCause", 1, |p, a| cause(p, a[0])),
            ("createRoutingAdmissionPhase", 1, |_, a| routing(a[0])),
            ("createQueuedTurnPreparation", 1, |p, a| queued(p, a[0])),
            ("deliverAfterPendingMemory", 3, |p, a| {
                deliver(p, a[0], a[1], a[2])
            }),
        ],
    )?
    .raw())
}

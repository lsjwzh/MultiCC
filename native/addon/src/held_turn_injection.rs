//! Held delivery sequencing and record projection. JS ports retain live stream
//! handles and history callbacks until their owning subsystems migrate to Rust.
use crate::event_push_ports::util::*;
use napi_derive::napi;
use std::ffi::CStr;
fn opt<'a>(d: L<'a>, key: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    let f = d.optional(key)?;
    if f.nullish()? {
        undef(d)
    } else {
        f.call(d, args)
    }
}
fn port<'a>(d: L<'a>, key: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    let f = d.get(key)?;
    if f.nullish()? {
        undef(d)
    } else {
        f.call_plain(args)
    }
}
fn log_message<'a>(d: L<'a>, args: &[L<'a>]) -> Result<L<'a>> {
    let f = d.get(c"log")?;
    if f.undefined()? {
        undef(d)
    } else {
        f.call_plain(args)
    }
}
fn dep(c: L<'_>) -> Result<L<'_>> {
    c.get(c"deps")
}
fn input(c: L<'_>) -> Result<L<'_>> {
    c.get(c"input")
}
fn snapshot<'a>(v: L<'a>, keys: &[&CStr]) -> Result<L<'a>> {
    let out = obj(v)?;
    for key in keys {
        out.set(key, v.get(key)?)?;
    }
    Ok(out)
}
fn identity(i: L<'_>) -> Result<L<'_>> {
    let o = i.get(c"opts")?;
    let item = i.get(c"item")?;
    let v = if o.optional(c"clientMsgId")?.truthy()? {
        o.get(c"clientMsgId")?
    } else {
        or(
            item.optional(c"payload")?.optional(c"clientMsgId")?,
            item.optional(c"id")?,
        )?
    };
    i.global()?.get(c"String")?.call_plain(&[v])
}
fn facts(r: L<'_>) -> Result<L<'_>> {
    if !r.truthy()? {
        return null(r);
    }
    let out = obj(r)?;
    for k in [
        c"cli",
        c"provider",
        c"providerSelection",
        c"model",
        c"effort",
        c"subagent",
        c"cliAccounts",
        c"pendingConfiguration",
    ] {
        out.set(k, coalesce(r.get(k)?, null(r)?)?)?;
    }
    let native_id = r.get(c"cliSessionId")?;
    out.set(
        c"nativeSessionId",
        if native_id.nullish()? {
            coalesce(r.get(c"_streamSessionId")?, null(r)?)?
        } else {
            native_id
        },
    )?;
    Ok(out)
}
fn contract<'a>(p: L<'a>, r: L<'a>) -> Result<L<'a>> {
    let f = facts(r)?;
    if f.truthy()? {
        call(p, c"spawnContract", &[f])
    } else {
        Ok(f)
    }
}
fn decide(c: L<'_>, saved: bool) -> Result<L<'_>> {
    let i = input(c)?;
    let d = dep(c)?;
    let id = i.get(c"sessionId")?;
    let record = port(d, c"getRecord", &[id])?;
    if !record.truthy()? {
        return null(c);
    }
    let live = match opt(d.get(c"chatStream")?, c"heldTurn", &[id, identity(i)?]) {
        Ok(v) => v,
        Err(e) => {
            caught_value(c, e)?;
            null(c)?
        }
    };
    if !live.truthy()? {
        return null(c);
    }
    let p = c.get(c"policy")?;
    let f = fields(
        c,
        &[
            ("held", flag(c, live.get(c"held")?.is_true()?)?),
            (
                "userTyped",
                call(p, c"isDirectUserTyped", &[i.get(c"item")?, i.get(c"opts")?])?,
            ),
            (
                "attributable",
                flag(c, live.get(c"attributable")?.is_true()?)?,
            ),
            (
                "turnActive",
                flag(c, port(d, c"isRunActive", &[id])?.is_true()?)?,
            ),
            ("processAlive", flag(c, live.get(c"alive")?.is_true()?)?),
            ("processStale", flag(c, live.get(c"stale")?.is_true()?)?),
            (
                "processContract",
                coalesce(live.get(c"contract")?, null(c)?)?,
            ),
            ("wantedContract", contract(p, record)?),
            ("deliverySettled", flag(c, saved)?),
            (
                "historyPending",
                flag(c, live.get(c"historyPending")?.is_true()?)?,
            ),
            (
                "historyWritten",
                flag(c, live.get(c"historyWritten")?.is_true()?)?,
            ),
        ],
    )?;
    call(p, c"mayInjectIntoHeldTurn", &[f])
}
fn failure<'a>(c: L<'a>, reason: &str) -> Result<L<'a>> {
    fields(
        c,
        &[("delivered", flag(c, false)?), ("reason", text(c, reason)?)],
    )
}
fn append(c: L<'_>) -> Result<L<'_>> {
    let d = dep(c)?;
    let i = input(c)?;
    let id = i.get(c"sessionId")?;
    let turn = port(d, c"activeTurnId", &[id])?;
    let f = d.get(c"appendMessage")?;
    if !callable(f)? {
        return flag(c, false);
    }
    let item = i.get(c"item")?;
    let o = i.get(c"opts")?;
    let row = fields(
        c,
        &[
            ("role", text(c, "user")?),
            ("content", i.get(c"text")?),
            ("ts", date_now(c)?),
            ("heldTurnInjected", flag(c, true)?),
        ],
    )?;
    if turn.truthy()? {
        row.set(c"turnId", turn)?;
    }
    let preferred = o.optional(c"clientMsgId")?;
    let client = if preferred.truthy()? {
        preferred
    } else {
        item.get(c"payload")?.optional(c"clientMsgId")?
    };
    if client.truthy()? {
        row.set(c"clientMsgId", client)?;
    }
    row.set(
        c"deliveryId",
        or(o.optional(c"deliveryId")?, item.get(c"id")?)?,
    )?;
    let origin = o.optional(c"originDispatchId")?;
    if origin.truthy()? {
        row.set(c"originDispatchId", origin)?;
    }
    f.call_plain(&[id, row])
}
fn finish<'a>(c: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let id = input(c)?.get(c"sessionId")?;
    if !a[0].truthy()? {
        log_message(
            dep(c)?,
            &[cat(
                c,
                &[text(c, "[held-turn] user row was not persisted for ")?, id],
            )?],
        )?;
        return failure(c, "row_not_persisted");
    }
    opt(c.get(c"written")?, c"acknowledgeHistory", &[])?;
    let identity = c.get(c"identity")?;
    log_message(
        dep(c)?,
        &[cat(
            c,
            &[
                text(c, "[held-turn] delivered ")?,
                identity,
                text(c, " into the held turn of ")?,
                id,
            ],
        )?],
    )?;
    fields(c, &[("delivered", flag(c, true)?), ("identity", identity)])
}
fn after_write<'a>(c: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let w = a[0];
    if !w.truthy()? || (!w.get(c"delivered")?.is_true()? && !w.get(c"appendOnly")?.is_true()?) {
        return fields(
            c,
            &[
                ("delivered", flag(c, false)?),
                (
                    "reason",
                    or(w.optional(c"reason")?, text(c, "write_failed")?)?,
                ),
            ],
        );
    }
    c.set(c"written", w)?;
    if c.get(c"saved")?.truthy()? {
        return finish(c, &mut [flag(c, true)?]);
    }
    let pending = recover(async_result(c, || append(c))?, c, |c, _| flag(c, false))?;
    then(pending, c, finish)
}
fn after_read<'a>(c: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    if a[0].nullish()? {
        return failure(c, "history_unavailable");
    }
    let saved = a[0].is_true()?;
    c.set(c"saved", flag(c, saved)?)?;
    let decision = decide(c, saved)?;
    if !decision.truthy()? {
        return null(c);
    }
    if !decision.get(c"inject")?.truthy()? {
        return fields(
            c,
            &[
                (
                    "delivered",
                    flag(c, decision.get(c"delivered")?.is_true()?)?,
                ),
                ("reason", decision.get(c"reason")?),
            ],
        );
    }
    let i = input(c)?;
    let pending = recover(
        async_result(c, || {
            call(
                dep(c)?.get(c"chatStream")?,
                c"injectHeldTurn",
                &[i.get(c"sessionId")?, i.get(c"text")?, c.get(c"identity")?],
            )
        })?,
        c,
        |c, _| null(c),
    )?;
    then(pending, c, after_write)
}
#[napi]
pub fn held_turn_injection_api(env: Env, policy: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, policy);
    let api = defaulted_methods(
        p,
        &[
            ("spawnContractFacts", 1, 1, |_, a| facts(a[0])),
            ("spawnContractOf", 1, 1, |p, a| contract(p, a[0])),
            ("createHeldTurnInjection", 0, 1, |p, a| {
                let d = with_default(a[0], obj(p)?)?;
                let d = snapshot(
                    d,
                    &[
                        c"getRecord",
                        c"chatStream",
                        c"isRunActive",
                        c"appendMessage",
                        c"activeTurnId",
                        c"hasPersistedDelivery",
                        c"log",
                    ],
                )?;
                let owner = fields(p, &[("policy", p), ("deps", d)])?;
                defaulted_methods(
                    owner,
                    &[
                        ("canInject", 0, 1, |p, a| {
                            let i = snapshot(
                                with_default(a[0], obj(p)?)?,
                                &[c"item", c"sessionId", c"text", c"opts"],
                            )?;
                            if !i.get(c"item")?.truthy()? || !i.get(c"sessionId")?.truthy()? {
                                return flag(p, false);
                            }
                            let c = copy(p, &[("input", i)])?;
                            flag(p, decide(c, false)?.optional(c"inject")?.is_true()?)
                        }),
                        ("tryInject", 0, 1, |p, a| {
                            async_result(p, || {
                                let i = snapshot(
                                    with_default(a[0], obj(p)?)?,
                                    &[c"item", c"sessionId", c"text", c"opts"],
                                )?;
                                let t = i.get(c"text")?;
                                if !i.get(c"item")?.truthy()?
                                    || !i.get(c"sessionId")?.truthy()?
                                    || t.kind()? != sys::ValueType::napi_string
                                    || !t.truthy()?
                                {
                                    return null(p);
                                }
                                let c = copy(p, &[("input", i), ("identity", identity(i)?)])?;
                                let read = async_result(c, || {
                                    if !c.get(c"identity")?.truthy()? {
                                        return flag(c, false);
                                    }
                                    let f = dep(c)?.get(c"hasPersistedDelivery")?;
                                    if f.kind()? == sys::ValueType::napi_undefined {
                                        return flag(c, false);
                                    }
                                    f.call_plain(&[i.get(c"sessionId")?, c.get(c"identity")?])
                                })?;
                                let read = then(read, c, |c, a| flag(c, a[0].is_true()?))?;
                                then(recover(read, c, |c, _| null(c))?, c, after_read)
                            })
                        }),
                    ],
                )
            }),
        ],
    )?;
    api.set(c"isDirectUserTyped", p.get(c"isDirectUserTyped")?)?;
    Ok(api.raw())
}

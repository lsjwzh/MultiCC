//! Switch orchestration stays in the owning isolate through live N-API values.
//! Rust owns gates, preparation locks, continuation order and transaction callbacks.
use crate::event_push_ports::util::*;
use napi_derive::napi;
use std::ffi::CStr;

const HOST_PATH: &str = "/api/__host/cli-switch";
fn opts(p: L<'_>) -> Result<L<'_>> {
    p.get(c"options")
}
fn host_binding(p: L<'_>) -> Result<L<'_>> {
    p.get(c"binding")
}
fn op<'a>(p: L<'a>, name: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    p.get(c"ops")?.get(name)?.call_plain(args)
}
fn plan<'a>(p: L<'a>, name: &str, input: L<'a>) -> Result<L<'a>> {
    op(p, c"call", &[text(p, name)?, input])
}
fn session<'a>(p: L<'a>, id: L<'a>) -> Result<L<'a>> {
    get(opts(p)?.get(c"records")?, id)
}
fn optional<'a>(o: L<'a>, key: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    let cb = o.get(key)?;
    if cb.nullish()? {
        undef(o)
    } else {
        cb.call(o, args)
    }
}
fn assign<'a>(target: L<'a>, source: L<'a>) -> Result<L<'a>> {
    call(
        target.global()?.get(c"Object")?,
        c"assign",
        &[target, source],
    )
}
fn failure(e: L<'_>) -> Result<L<'_>> {
    let status = if e.truthy()? {
        e.get(c"status")?
    } else {
        undef(e)?
    };
    let code = if e.truthy()? {
        e.get(c"code")?
    } else {
        undef(e)?
    };
    let message = if e.truthy()? {
        e.get(c"message")?
    } else {
        undef(e)?
    };
    let valid = integer(status)? && status.number()? >= 400. && status.number()? < 600.;
    fields(
        e,
        &[
            ("ok", flag(e, false)?),
            ("status", if valid { status } else { num(e, 500.)? }),
            (
                "code",
                if code.kind()? == sys::ValueType::napi_string {
                    code
                } else {
                    null(e)?
                },
            ),
            (
                "safeMessage",
                if e.truthy()?
                    && e.get(c"safe")?.truthy()?
                    && message.kind()? == sys::ValueType::napi_string
                {
                    message
                } else {
                    null(e)?
                },
            ),
            (
                "detail",
                if e.truthy()? {
                    if message.truthy()? {
                        message
                    } else {
                        or(string(e)?, text(e, "cli switch failed")?)?
                    }
                } else {
                    text(e, "cli switch failed")?
                },
            ),
        ],
    )
}
fn fail<'a>(p: L<'a>, message: &str) -> Result<L<'a>> {
    failure(error_value(p, message)?)
}
fn answer<'a>(p: L<'a>, status: L<'a>, body: L<'a>) -> Result<L<'a>> {
    fields(
        p,
        &[("ok", flag(p, true)?), ("status", status), ("body", body)],
    )
}
fn clear_auto<'a>(p: L<'a>, id: L<'a>) -> Result<L<'a>> {
    optional(opts(p)?, c"clearAutoProviderSession", &[id])
}
fn response<'a>(p: L<'a>, mode: &str, sess: L<'a>, extra: L<'a>) -> Result<L<'a>> {
    op(p, c"responseBody", &[text(p, mode)?, sess, extra])
}
fn mutate<'a>(p: L<'a>, label: &str, ctx: L<'a>, run: Action) -> Result<L<'a>> {
    call(
        opts(p)?.get(c"sessionPersistence")?,
        c"mutate",
        &[text(p, label)?, function(ctx, "", 0, 0, run)?],
    )
}
fn warn<'a>(p: L<'a>, message: &str, e: L<'a>, code: bool) -> Result<()> {
    let detail = if code {
        or(e.optional(c"code")?, e.optional(c"message")?)?
    } else {
        e.optional(c"message")?
    };
    call(
        p.global()?.get(c"console")?,
        c"warn",
        &[text(p, message)?, detail],
    )?;
    Ok(())
}
fn snapshot<'a>(p: L<'a>, sess: L<'a>) -> Result<L<'a>> {
    let ctx = fields(p, &[("p", p), ("session", sess)])?;
    let pending = async_result(p, || {
        call(
            opts(p)?,
            c"gitWorktreeSnapshot",
            &[
                call(opts(p)?, c"cwdForSession", &[sess])?,
                or(sess.get(c"branch")?, null(p)?)?,
            ],
        )
    })?;
    recover(
        then(pending, ctx, |_, a| {
            let value = a[0];
            fields(
                value,
                &[
                    ("branch", value.get(c"branch")?),
                    ("head", value.get(c"head")?),
                    ("changes", value.get(c"changes")?),
                ],
            )
        })?,
        ctx,
        |ctx, _| {
            fields(
                ctx,
                &[
                    (
                        "branch",
                        or(ctx.get(c"session")?.get(c"branch")?, null(ctx)?)?,
                    ),
                    ("head", null(ctx)?),
                    ("changes", array(ctx)?),
                ],
            )
        },
    )
}
fn prepare<'a>(p: L<'a>, sess: L<'a>, cli: L<'a>, options: L<'a>) -> Result<L<'a>> {
    async_result(p, || {
        let target = parse(stringify(sess)?)?;
        call(
            opts(p)?,
            c"activateCliState",
            &[
                target,
                cli,
                fields(
                    p,
                    &[
                        ("fresh", flag(p, options.get(c"fresh")?.is_true()?)?),
                        ("defaults", op(p, c"cliSwitchDefaults", &[cli])?),
                    ],
                )?,
            ],
        )?;
        let input = plan(
            p,
            "prepareRoute",
            fields(
                p,
                &[
                    ("targetCli", cli),
                    ("sessionId", sess.get(c"id")?),
                    ("fresh", flag(p, options.get(c"fresh")?.is_true()?)?),
                    ("target", pick(target, &[c"cliSessionId", c"provider"])?),
                    (
                        "providerSupplied",
                        flag(p, !options.get(c"provider")?.undefined()?)?,
                    ),
                    ("provider", options.get(c"provider")?),
                ],
            )?,
        )?;
        let ctx = fields(p, &[("p", p), ("target", target), ("cli", cli)])?;
        then(
            p.get(c"prepareRoute")?.call_plain(&[input])?,
            ctx,
            |ctx, a| {
                let prepared = a[0];
                if prepared.get(c"probeHandled")?.truthy()? {
                    return Ok(prepared);
                }
                ctx.set(c"prepared", prepared)?;
                let p = ctx.get(c"p")?;
                let probe = async_result(p, || {
                    or(
                        opts(p)?.get(c"nativeSessionExists")?,
                        host_binding(p)?
                            .get(c"sessionProbe")?
                            .get(c"nativeSessionExistsAsync")?,
                    )?
                    .call_plain(&[
                        ctx.get(c"cli")?,
                        ctx.get(c"target")?
                            .get(c"cliStates")?
                            .get_key(ctx.get(c"cli")?)?,
                    ])
                })?;
                then(recover(probe, ctx, |p, _| null(p))?, ctx, |ctx, a| {
                    let prepared = ctx.get(c"prepared")?;
                    prepared.assign(c"nativeSessionExists", a[0])?;
                    Ok(prepared)
                })
            },
        )
    })
}
fn queue<'a>(p: L<'a>, sess: L<'a>, cli: L<'a>, fresh: L<'a>) -> Result<L<'a>> {
    let draft = parse(stringify(sess)?)?;
    let stage = plan(
        p,
        "stagePlan",
        fields(
            p,
            &[
                ("cli", sess.get(c"cli")?),
                ("pending", sess.get(c"pendingConfiguration")?),
                ("targetCli", cli),
                ("fresh", fresh),
            ],
        )?,
    )?;
    if eq(stage.get(c"action")?, "desired")? {
        let pending = sess.get(c"pendingConfiguration")?;
        draft.assign(c"cli", pending.get(c"cli")?)?;
        assign(draft, pending.get(c"profile")?)?;
    } else if eq(stage.get(c"action")?, "activate")? {
        call(
            opts(p)?,
            c"activateCliState",
            &[
                draft,
                cli,
                fields(
                    p,
                    &[
                        ("fresh", fresh),
                        ("defaults", op(p, c"cliSwitchDefaults", &[cli])?),
                    ],
                )?,
            ],
        )?;
        op(p, c"followSubagentDefault", &[draft])?;
    }
    let ctx = fields(
        p,
        &[
            ("p", p),
            ("session", sess),
            ("draft", draft),
            ("fresh", fresh),
        ],
    )?;
    mutate(p, "http.stage-cli-switch", ctx, |ctx, _| {
        let p = ctx.get(c"p")?;
        let draft = ctx.get(c"draft")?;
        ctx.get(c"session")?.assign(
            c"pendingConfiguration",
            plan(
                p,
                "stageConfiguration",
                fields(
                    p,
                    &[
                        (
                            "draft",
                            copy(
                                op(p, c"sessionFacts", &[draft])?,
                                &[
                                    ("subagent", draft.get(c"subagent")?),
                                    ("rolePrompt", draft.get(c"rolePrompt")?),
                                ],
                            )?,
                        ),
                        ("fresh", ctx.get(c"fresh")?),
                        ("nowIso", iso(date_now(p)?)?),
                    ],
                )?,
            )?,
        )?;
        undef(p)
    })?;
    let event = fields(
        p,
        &[
            ("type", text(p, "session_configuration_pending")?),
            ("sessionId", sess.get(c"id")?),
            ("pendingConfiguration", sess.get(c"pendingConfiguration")?),
        ],
    )?;
    call(opts(p)?, c"chatBroadcast", &[sess.get(c"id")?, event])?;
    call(
        opts(p)?,
        c"workspaceBroadcast",
        &[sess.get(c"dirId")?, event],
    )?;
    response(p, "staged", sess, obj(p)?)
}
fn reservation<'a>(p: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let observe = || {
        let o = opts(p)?;
        let cb = o.get(c"pendingAutoCliSwitch")?;
        if cb.nullish()? {
            return undef(p);
        }
        cb.call(
            o,
            &[
                id,
                or(session(p, id)?.optional(c"cli")?, text(p, "claude")?)?,
            ],
        )
    };
    match observe() {
        Ok(v) => fields(p, &[("reservation", flag(p, v.truthy()?)?)]),
        Err(e) => {
            warn(
                p,
                "[cli-switch] auto provider lane reservation unavailable; turn deferred:",
                caught_value(p, e)?,
                false,
            )?;
            fields(p, &[("reservationFailed", flag(p, true)?)])
        }
    }
}
fn current<'a>(p: L<'a>, id: L<'a>) -> Result<L<'a>> {
    plan(p, "currentAllowed", reservation(p, id)?)
}
fn unchanged<'a>(p: L<'a>, id: L<'a>, sess: L<'a>, signature: L<'a>) -> Result<bool> {
    Ok(session(p, id)?.equals(sess)? && stringify(sess)?.equals(signature)?)
}
fn allowed<'a>(p: L<'a>, id: L<'a>, sess: L<'a>, signature: L<'a>) -> Result<bool> {
    let changed = !unchanged(p, id, sess, signature)?;
    plan(
        p,
        "preparedGate",
        fields(
            p,
            &[
                ("changed", flag(p, changed)?),
                (
                    "busy",
                    if changed {
                        flag(p, false)?
                    } else {
                        op(p, c"configurationBusy", &[id])?
                    },
                ),
            ],
        )?,
    )?
    .truthy()
}
fn release(ctx: L<'_>) -> Result<()> {
    let locks = ctx.get(c"p")?.get(c"preparations")?;
    let id = ctx.get(c"id")?;
    if get(locks, id)?.equals(ctx.get(c"operation")?)? {
        delete(locks, id)?;
    }
    Ok(())
}
fn guarded<'a>(p: L<'a>, id: L<'a>, prepare: L<'a>) -> Result<L<'a>> {
    let locks = p.get(c"preparations")?;
    if has(locks, id)? {
        return null(p);
    }
    let operation = call(resolved(undef(p)?)?, c"then", &[prepare])?;
    put(locks, id, operation)?;
    let ctx = fields(p, &[("p", p), ("id", id), ("operation", operation)])?;
    let clear = function(ctx, "", 0, 0, |ctx, _| {
        release(ctx)?;
        undef(ctx)
    })?;
    call(operation, c"then", &[clear, clear])?;
    Ok(operation)
}
fn facts<'a>(p: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let sess = session(p, id)?;
    fields(
        p,
        &[
            ("ok", flag(p, true)?),
            ("exists", flag(p, sess.truthy()?)?),
            (
                "internalSlot",
                flag(
                    p,
                    sess.truthy()? && sess.get(c"taskExecutionSlot")?.is_true()?,
                )?,
            ),
            ("session", op(p, c"sessionFacts", &[sess])?),
            ("supported", opts(p)?.get(c"supportedClis")?),
        ],
    )
}
fn noop<'a>(p: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let sess = session(p, id)?;
    if !sess.truthy()? {
        return fail(p, "session not found");
    }
    let ctx = fields(p, &[("p", p), ("session", sess)])?;
    mutate(p, "http.switch-cli-noop", ctx, |ctx, _| {
        call(
            opts(ctx.get(c"p")?)?,
            c"ensureCliStates",
            &[ctx.get(c"session")?],
        )
    })?;
    clear_auto(p, sess.get(c"id")?)?;
    fields(
        p,
        &[
            ("ok", flag(p, true)?),
            (
                "body",
                response(
                    p,
                    "noop",
                    sess,
                    fields(
                        p,
                        &[(
                            "pendingCliHandoff",
                            plan(
                                p,
                                "handoffSummary",
                                fields(p, &[("handoff", sess.get(c"pendingCliHandoff")?)])?,
                            )?,
                        )],
                    )?,
                )?,
            ),
        ],
    )
}
fn ready(ctx: L<'_>) -> Result<L<'_>> {
    let p = ctx.get(c"p")?;
    let sess = ctx.get(c"session")?;
    let cli = ctx.get(c"cli")?;
    let f = fields(
        p,
        &[
            ("targetCli", cli),
            (
                "available",
                flag(
                    p,
                    ctx.get(c"availability")?
                        .get_key(cli)?
                        .optional(c"available")?
                        .truthy()?,
                )?,
            ),
            (
                "pending",
                flag(p, sess.get(c"pendingConfiguration")?.truthy()?)?,
            ),
            (
                "preparing",
                flag(p, has(p.get(c"preparations")?, sess.get(c"id")?)?)?,
            ),
        ],
    )?;
    let stage = plan(p, "manualReady", f)?;
    if eq(stage.get(c"action")?, "observeBusy")? {
        f.set(c"busy", op(p, c"configurationBusy", &[sess.get(c"id")?])?)?;
        plan(p, "manualReady", f)
    } else {
        Ok(stage)
    }
}
fn queued(ctx: L<'_>) -> Result<L<'_>> {
    let p = ctx.get(c"p")?;
    answer(
        p,
        num(p, 200.)?,
        queue(
            p,
            ctx.get(c"session")?,
            ctx.get(c"cli")?,
            ctx.get(c"fresh")?,
        )?,
    )
}
fn switch<'a>(p: L<'a>, id: L<'a>, cli: L<'a>, fresh: L<'a>) -> Result<L<'a>> {
    let pending = async_result(p, || {
        let sess = session(p, id)?;
        if !sess.truthy()? {
            return fail(p, "session not found");
        }
        let ctx = fields(
            p,
            &[
                ("p", p),
                ("session", sess),
                ("cli", cli),
                ("fresh", fresh),
                (
                    "availability",
                    call(opts(p)?, c"cliAvailabilitySummary", &[])?,
                ),
            ],
        )?;
        let stage = ready(ctx)?;
        if eq(stage.get(c"action")?, "respond")? {
            return answer(p, stage.get(c"status")?, stage.get(c"body")?);
        }
        if eq(stage.get(c"action")?, "queue")? {
            return queued(ctx);
        }
        then(snapshot(p, sess)?, ctx, |ctx, a| {
            let p = ctx.get(c"p")?;
            let sess = ctx.get(c"session")?;
            ctx.set(c"gitSnapshot", a[0])?;
            if eq(ready(ctx)?.get(c"action")?, "queue")? {
                return queued(ctx);
            }
            ctx.set(c"signature", stringify(sess)?)?;
            let preparation = prepare(
                p,
                sess,
                ctx.get(c"cli")?,
                fields(p, &[("fresh", ctx.get(c"fresh")?)])?,
            )?;
            let id = sess.get(c"id")?;
            ctx.set(c"id", id)?;
            ctx.set(c"operation", preparation)?;
            put(p.get(c"preparations")?, id, preparation)?;
            // finally executes before the signature/busy gate on either outcome.
            call(
                resolved(preparation)?,
                c"then",
                &[
                    function(ctx, "", 1, 1, |ctx, a| {
                        release(ctx)?;
                        finish_switch(ctx, a[0])
                    })?,
                    function(ctx, "", 1, 1, |ctx, a| {
                        release(ctx)?;
                        Err(a[0].throw_error())
                    })?,
                ],
            )
        })
    })?;
    recover(pending, p, |_, a| failure(a[0]))
}
fn finish_switch<'a>(ctx: L<'a>, prepared: L<'a>) -> Result<L<'a>> {
    let p = ctx.get(c"p")?;
    let sess = ctx.get(c"session")?;
    if !allowed(p, sess.get(c"id")?, sess, ctx.get(c"signature")?)? {
        let conflict = plan(p, "manualConflict", obj(p)?)?;
        return answer(p, conflict.get(c"status")?, conflict.get(c"body")?);
    }
    ctx.set(c"prepared", prepared)?;
    let switched = mutate(p, "http.switch-cli", ctx, |ctx, _| {
        op(
            ctx.get(c"p")?,
            c"performCliSwitch",
            &[
                ctx.get(c"session")?,
                ctx.get(c"cli")?,
                copy(
                    pick(ctx, &[c"fresh", c"gitSnapshot", c"prepared"])?,
                    &[("deferEffects", flag(ctx, true)?)],
                )?,
            ],
        )
    })?;
    call(switched, c"publish", &[])?;
    clear_auto(p, sess.get(c"id")?)?;
    answer(
        p,
        num(p, 200.)?,
        response(
            p,
            "switched",
            sess,
            fields(
                p,
                &[
                    ("fromCli", switched.get(c"result")?.get(c"fromCli")?),
                    ("handoffId", switched.get(c"handoff")?.get(c"id")?),
                    ("reusedTarget", switched.get(c"result")?.get(c"reused")?),
                    ("fresh", ctx.get(c"fresh")?),
                    ("cliAvailability", ctx.get(c"availability")?),
                ],
            )?,
        )?,
    )
}

fn auto_switch<'a>(p: L<'a>, id: L<'a>, turn: L<'a>, text_: L<'a>) -> Result<L<'a>> {
    async_result(p, || {
        let sess = session(p, id)?;
        let pool = sess.optional(c"providerSelection")?;
        let f = fields(
            p,
            &[
                ("pool", pool),
                (
                    "pending",
                    flag(p, sess.optional(c"pendingConfiguration")?.truthy()?)?,
                ),
                (
                    "planner",
                    flag(p, callable(opts(p)?.get(c"planAutoCliSwitch")?)?)?,
                ),
            ],
        )?;
        let mut gate = plan(p, "autoGate", f)?;
        loop {
            if eq(gate.get(c"action")?, "observeBusy")? {
                f.set(c"busy", op(p, c"configurationBusy", &[id])?)?;
            } else if eq(gate.get(c"action")?, "observeReservation")? {
                assign(f, reservation(p, id)?)?;
            } else {
                break;
            }
            gate = plan(p, "autoGate", f)?;
        }
        if eq(gate.get(c"action")?, "clear")? {
            clear_auto(p, id)?;
        }
        if eq(gate.get(c"action")?, "allow")? {
            return flag(p, true);
        }
        if !eq(gate.get(c"action")?, "plan")? {
            return current(p, id);
        }
        let availability = or(call(opts(p)?, c"cliAvailabilitySummary", &[])?, obj(p)?)?;
        let pending = call(
            opts(p)?,
            c"planAutoCliSwitch",
            &[fields(
                p,
                &[("session", sess), ("text", text_), ("turnOptions", turn)],
            )?],
        )?;
        let ctx = fields(
            p,
            &[
                ("p", p),
                ("id", id),
                ("session", sess),
                ("pool", pool),
                ("availability", availability),
                ("signatureBeforePlan", stringify(sess)?),
            ],
        )?;
        // A synchronous planner must not acquire an extra microtask boundary.
        if pending.truthy()? && callable(pending.get(c"then")?)? {
            then(pending, ctx, auto_planned)
        } else {
            auto_planned(ctx, &mut [pending])
        }
    })
}
fn auto_planned<'a>(ctx: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let p = ctx.get(c"p")?;
    let id = ctx.get(c"id")?;
    let sess = ctx.get(c"session")?;
    let choice = a[0];
    if !unchanged(p, id, sess, ctx.get(c"signatureBeforePlan")?)? {
        return flag(p, false);
    }
    let from = or(sess.get(c"cli")?, text(p, "claude")?)?;
    let available = ctx
        .get(c"availability")?
        .get_key(choice.optional(c"cli")?)?
        .optional(c"available")?
        .truthy()?;
    if !plan(
        p,
        "autoPlanGate",
        fields(
            p,
            &[
                ("plan", choice),
                ("cli", from),
                ("available", flag(p, available)?),
            ],
        )?,
    )?
    .get(c"prepare")?
    .truthy()?
    {
        return current(p, id);
    }
    ctx.set(c"choice", choice)?;
    ctx.set(c"fromCli", from)?;
    ctx.set(c"signature", stringify(sess)?)?;
    then(
        prepare(
            p,
            sess,
            choice.get(c"cli")?,
            fields(p, &[("provider", choice.get(c"providerId")?)])?,
        )?,
        ctx,
        |ctx, a| {
            let p = ctx.get(c"p")?;
            let id = ctx.get(c"id")?;
            let sess = ctx.get(c"session")?;
            if !allowed(p, id, sess, ctx.get(c"signature")?)? {
                return current(p, id);
            }
            let choice = ctx.get(c"choice")?;
            let vendor = call(
                host_binding(p)?.get(c"nativeVendor")?,
                c"nativeVendorOf",
                &[choice.get(c"providerId")?],
            )?;
            let commit = plan(
                p,
                "autoCommit",
                fields(
                    p,
                    &[
                        ("plan", choice),
                        ("fromCli", ctx.get(c"fromCli")?),
                        ("nativeVendor", flag(p, !vendor.equals(null(p)?)?)?),
                    ],
                )?,
            )?;
            ctx.set(c"commit", commit)?;
            ctx.set(c"prepared", a[0])?;
            mutate(p, "runtime.auto-provider-cli-switch", ctx, |ctx, _| {
                let p = ctx.get(c"p")?;
                let sess = ctx.get(c"session")?;
                let commit = ctx.get(c"commit")?;
                ctx.set(
                    c"switched",
                    op(
                        p,
                        c"performCliSwitch",
                        &[
                            sess,
                            ctx.get(c"choice")?.get(c"cli")?,
                            fields(
                                p,
                                &[
                                    ("deferEffects", flag(p, true)?),
                                    ("prepared", ctx.get(c"prepared")?),
                                ],
                            )?,
                        ],
                    )?,
                )?;
                if commit.get(c"restorePool")?.truthy()? {
                    sess.assign(c"providerSelection", ctx.get(c"pool")?)?;
                }
                assign(sess, commit.get(c"fields")?)?;
                sess.get(c"pendingCliHandoff")?
                    .assign(c"reason", commit.get(c"reason")?)?;
                call(opts(p)?, c"rememberActiveCliState", &[sess])?;
                undef(p)
            })?;
            call(ctx.get(c"switched")?, c"publish", &[])?;
            call(opts(p)?, c"chatBroadcast", &[id, commit.get(c"event")?])?;
            current(p, id)
        },
    )
}
fn selection<'a>(p: L<'a>, sess: L<'a>) -> Result<L<'a>> {
    host_binding(p)?
        .get(c"autoProviderConfig")?
        .get(c"selectionKey")?
        .call_plain(&[sess.get(c"providerSelection")?])
}
fn apply_pending<'a>(p: L<'a>, id: L<'a>, turn: L<'a>) -> Result<L<'a>> {
    async_result(p, || {
        let sess = session(p, id)?;
        let pending = sess.optional(c"pendingConfiguration")?;
        let f = fields(
            p,
            &[("pending", flag(p, pending.truthy()?)?), ("options", turn)],
        )?;
        let mut gate = plan(p, "pendingGate", f)?;
        if eq(gate.get(c"action")?, "observe")? {
            f.set(c"observed", flag(p, true)?)?;
            f.set(c"busy", op(p, c"configurationBusy", &[id])?)?;
            f.set(
                c"chatBusy",
                call(
                    host_binding(p)?.get(c"getNative")?.call_plain(&[])?,
                    c"sessionRuntimeIsChatStateBusy",
                    &[get(opts(p)?.get(c"chatSessions")?, id)?],
                )?,
            )?;
            gate = plan(p, "pendingGate", f)?;
        }
        if eq(gate.get(c"action")?, "observeAvailability")? {
            let available = call(opts(p)?, c"cliAvailabilitySummary", &[])?
                .get_key(pending.optional(c"cli")?)?
                .optional(c"available")?
                .truthy()?;
            gate = plan(
                p,
                "pendingGate",
                copy(f, &[("available", flag(p, available)?)])?,
            )?;
        }
        if !eq(gate.get(c"action")?, "prepare")? {
            return flag(p, eq(gate.get(c"action")?, "allow")?);
        }
        let ctx = fields(
            p,
            &[
                ("p", p),
                ("id", id),
                ("session", sess),
                ("pending", pending),
                ("signature", stringify(sess)?),
            ],
        )?;
        then(
            prepare(
                p,
                sess,
                pending.get(c"cli")?,
                fields(
                    p,
                    &[
                        ("fresh", pending.get(c"fresh")?),
                        ("provider", pending.get(c"profile")?.get(c"provider")?),
                    ],
                )?,
            )?,
            ctx,
            |ctx, a| {
                let p = ctx.get(c"p")?;
                let id = ctx.get(c"id")?;
                let sess = ctx.get(c"session")?;
                let pending = ctx.get(c"pending")?;
                if !allowed(p, id, sess, ctx.get(c"signature")?)? {
                    return flag(p, false);
                }
                let commit = plan(
                    p,
                    "pendingCommit",
                    fields(
                        p,
                        &[
                            ("pending", pending),
                            ("cli", or(sess.get(c"cli")?, text(p, "claude")?)?),
                            ("nativeSessionExists", a[0].get(c"nativeSessionExists")?),
                            ("sessionId", id),
                        ],
                    )?,
                )?;
                ctx.set(c"commit", commit)?;
                ctx.set(c"prepared", a[0])?;
                mutate(p, "runtime.apply-pending-configuration", ctx, |ctx, _| {
                    let p = ctx.get(c"p")?;
                    let sess = ctx.get(c"session")?;
                    let pending = ctx.get(c"pending")?;
                    let before = selection(p, sess)?;
                    if ctx.get(c"commit")?.get(c"switch")?.truthy()? {
                        ctx.set(
                            c"switched",
                            op(
                                p,
                                c"performCliSwitch",
                                &[
                                    sess,
                                    pending.get(c"cli")?,
                                    fields(
                                        p,
                                        &[
                                            ("fresh", pending.get(c"fresh")?),
                                            ("deferEffects", flag(p, true)?),
                                            ("prepared", ctx.get(c"prepared")?),
                                        ],
                                    )?,
                                ],
                            )?,
                        )?;
                    }
                    assign(sess, pending.get(c"profile")?)?;
                    if plan(
                        p,
                        "configurationChanged",
                        fields(p, &[("before", before), ("after", selection(p, sess)?)])?,
                    )?
                    .truthy()?
                    {
                        sess.delete(c"autoProviderLastRoute")?;
                    }
                    sess.delete(c"pendingConfiguration")?;
                    call(opts(p)?, c"rememberActiveCliState", &[sess])?;
                    undef(p)
                })?;
                clear_auto(p, id)?;
                if ctx.get(c"switched")?.truthy()? {
                    call(ctx.get(c"switched")?, c"publish", &[])?;
                } else if commit.get(c"closeStream")?.truthy()? {
                    call(
                        call(opts(p)?, c"getChatStream", &[])?,
                        c"close",
                        &[sess.get(c"id")?],
                    )?;
                }
                call(opts(p)?, c"chatBroadcast", &[id, commit.get(c"event")?])?;
                call(
                    opts(p)?,
                    c"workspaceBroadcast",
                    &[sess.get(c"dirId")?, commit.get(c"event")?],
                )?;
                call(
                    opts(p)?,
                    c"appendEvent",
                    &[
                        sess.get(c"dirId")?,
                        text(p, "session_configuration_applied")?,
                        text(p, "已应用下一轮 AI 配置")?,
                        id,
                    ],
                )?;
                flag(p, true)
            },
        )
    })
}
fn turn<'a>(p: L<'a>, id: L<'a>, options: L<'a>, text_: L<'a>) -> Result<L<'a>> {
    let ctx = fields(
        p,
        &[("p", p), ("id", id), ("turn", options), ("text", text_)],
    )?;
    let result = guarded(
        p,
        id,
        function(ctx, "", 0, 0, |ctx, _| {
            let p = ctx.get(c"p")?;
            then(
                apply_pending(p, ctx.get(c"id")?, ctx.get(c"turn")?)?,
                ctx,
                |ctx, a| {
                    if a[0].equals(flag(ctx, false)?)? {
                        return flag(ctx, false);
                    }
                    let p = ctx.get(c"p")?;
                    let auto =
                        auto_switch(p, ctx.get(c"id")?, ctx.get(c"turn")?, ctx.get(c"text")?)?;
                    let auto = recover(auto, ctx, |ctx, a| {
                        warn(
                            ctx,
                            "[cli-switch] auto provider lane switch failed:",
                            a[0],
                            false,
                        )?;
                        current(ctx.get(c"p")?, ctx.get(c"id")?)
                    })?;
                    then(auto, ctx, |ctx, a| {
                        if a[0].equals(flag(ctx, false)?)? {
                            return flag(ctx, false);
                        }
                        let p = ctx.get(c"p")?;
                        let settling = async_result(p, || {
                            let stream = call(opts(p)?, c"getChatStream", &[])?;
                            if stream.nullish()? {
                                undef(p)
                            } else {
                                optional(stream, c"settle", &[ctx.get(c"id")?])
                            }
                        })?;
                        call(
                            resolved(settling)?,
                            c"then",
                            &[
                                function(ctx, "", 1, 1, |ctx, _| {
                                    current(ctx.get(c"p")?, ctx.get(c"id")?)
                                })?,
                                function(ctx, "", 1, 1, |ctx, a| {
                                    warn(ctx,"[cli-switch] previous CLI process has not exited yet; turn deferred:",a[0],true)?;
                                    flag(ctx, false)
                                })?,
                            ],
                        )
                    })
                },
            )
        })?,
    )?;
    if result.truthy()? {
        Ok(result)
    } else {
        resolved(flag(p, false)?)
    }
}

fn string_field<'a>(body: L<'a>, key: &CStr) -> Result<L<'a>> {
    let v = body.get(key)?;
    if v.kind()? == sys::ValueType::napi_string {
        Ok(v)
    } else {
        text(body, "")
    }
}
fn mount<'a>(binding: L<'a>, app: L<'a>, options: L<'a>) -> Result<L<'a>> {
    if !app.truthy()? || !callable(app.get(c"post")?)? {
        return Err(app.type_error("[cli-switch-host] Express-compatible app is required"));
    }
    let facts = options.get(c"facts")?;
    let noop = options.get(c"noop")?;
    let switch = options.get(c"switch")?;
    if !callable(facts)? || !callable(noop)? || !callable(switch)? {
        return Err(app.type_error("[cli-switch-host] facts, noop and switch are required"));
    }
    let local = options.get(c"isLocal")?;
    let local = if local.truthy()? {
        local
    } else {
        binding.get(c"requestLocality")?.get(c"isLocalRequest")?
    };
    let ctx = fields(
        app,
        &[
            ("facts", facts),
            ("noop", noop),
            ("switch", switch),
            ("local", local),
        ],
    )?;
    call(
        app,
        c"post",
        &[
            text(app, HOST_PATH)?,
            function(ctx, "", 2, 2, |ctx, a| {
                let req = a[0];
                let res = a[1];
                if !ctx.get(c"local")?.call_plain(&[req])?.truthy()? {
                    return call(
                        call(res, c"status", &[num(ctx, 404.)?])?,
                        c"json",
                        &[fields(ctx, &[("error", text(ctx, "not found")?)])?],
                    );
                }
                let body = req.get(c"body")?;
                let body = if body.truthy()? && object(body)? && !body.is_array()? {
                    body
                } else {
                    obj(ctx)?
                };
                let mode = body.get(c"op")?;
                if eq(mode, "facts")? || eq(mode, "noop")? {
                    let key = if eq(mode, "facts")? {
                        c"facts"
                    } else {
                        c"noop"
                    };
                    let id = string_field(body, c"sessionId")?;
                    let result = (|| {
                        let json = res.get(c"json")?;
                        let value = ctx.get(key)?.call_plain(&[id])?;
                        json.call(res, &[value])
                    })();
                    return result
                        .or_else(|err| call(res, c"json", &[failure(caught_value(ctx, err)?)?]));
                }
                if eq(mode, "switch")? {
                    let id = string_field(body, c"sessionId")?;
                    let cli = string_field(body, c"targetCli")?;
                    if !id.truthy()? || !cli.truthy()? {
                        return call(
                            res,
                            c"json",
                            &[fail(ctx, "sessionId and targetCli are required")?],
                        );
                    }
                    let result = ctx.get(c"switch")?.call_plain(&[
                        id,
                        cli,
                        flag(ctx, body.get(c"fresh")?.is_true()?)?,
                    ]);
                    let pending = match result {
                        Ok(v) => v,
                        Err(e) => return call(res, c"json", &[failure(caught_value(ctx, e)?)?]),
                    };
                    return call(
                        resolved(pending)?,
                        c"then",
                        &[
                            function(res, "", 1, 1, |res, a| call(res, c"json", &[a[0]]))?,
                            function(res, "", 1, 1, |res, a| {
                                call(res, c"json", &[failure(a[0])?])
                            })?,
                        ],
                    );
                }
                call(
                    call(res, c"status", &[num(ctx, 400.)?])?,
                    c"json",
                    &[fields(
                        ctx,
                        &[("error", text(ctx, "unknown host operation")?)],
                    )?],
                )
            })?,
        ],
    )?;
    undef(app)
}
fn create<'a>(binding: L<'a>, options: L<'a>, ops: L<'a>) -> Result<L<'a>> {
    let p = fields(
        binding,
        &[
            ("binding", binding),
            ("options", options),
            ("ops", ops),
            ("preparations", map(binding)?),
            (
                "prepareRoute",
                or(
                    options.get(c"prepareCliSwitchRoute")?,
                    binding.get(c"prepareCliSwitchRoute")?,
                )?,
            ),
            (
                "tools",
                call(binding.get(c"cliTools")?, c"createCliToolsHost", &[options])?,
            ),
        ],
    )?;
    let api = defaulted_methods(
        p,
        &[
            ("mountRoutes", 2, 2, |p, a| {
                let app = a[0];
                if !app.truthy()? || !callable(app.get(c"post")?)? {
                    return Err(p.type_error("[cli-switch-runtime] app.post is required"));
                }
                if !callable(app.get(c"get")?)? {
                    return Err(p.type_error("[cli-switch-runtime] app.get is required"));
                }
                if !callable(a[1])? {
                    return Err(p.type_error("[cli-switch-runtime] asyncHandler is required"));
                }
                let handlers = methods(
                    p,
                    &[
                        ("facts", 1, |p, a| facts(p, a[0])),
                        ("noop", 1, |p, a| noop(p, a[0])),
                        ("switch", 3, |p, a| switch(p, a[0], a[1], a[2])),
                    ],
                )?;
                handlers.set(c"isLocal", opts(p)?.get(c"isLocalRequest")?)?;
                mount(host_binding(p)?, app, handlers)?;
                call(p.get(c"tools")?, c"mountRoutes", &[app, a[1]])?;
                undef(p)
            }),
            ("cliSwitchGitSnapshot", 1, 1, |p, a| snapshot(p, a[0])),
            ("withConfigurationPreparation", 2, 2, |p, a| {
                guarded(p, a[0], a[1])
            }),
            ("applyPendingConfiguration", 1, 3, |p, a| {
                turn(
                    p,
                    a[0],
                    default_object(a[1])?,
                    with_default(a[2], text(p, "")?)?,
                )
            }),
        ],
    )?;
    api.set(
        c"startUpdateWatch",
        p.get(c"tools")?.get(c"startUpdateWatch")?,
    )?;
    for key in [
        c"cliSwitchDefaults",
        c"cliSwitchBusyState",
        c"performCliSwitch",
        c"consumePendingCliHandoff",
    ] {
        api.set(key, ops.get(key)?)?;
    }
    api.freeze()
}
#[napi]
pub fn cli_switch_host_api(env: Env, binding: Unknown<'_>) -> Result<sys::napi_value> {
    let binding = L::new(&env, binding);
    let api = defaulted_methods(
        binding,
        &[
            ("hostFailure", 1, 1, |_, a| failure(a[0])),
            ("mountCliSwitchHostRoute", 1, 2, |binding, a| {
                mount(binding, a[0], default_object(a[1])?)
            }),
            ("createSwitchHost", 2, 2, |binding, a| {
                create(binding, a[0], a[1])
            }),
        ],
    )?;
    api.set(c"HOST_PATH", text(binding, HOST_PATH)?)?;
    Ok(api.raw())
}

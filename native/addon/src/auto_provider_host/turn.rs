use super::*;

fn native<'a>(f: L<'a>, name: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    let answer = call(f.get(c"state")?, name, args)?;
    if answer.nullish()? {
        null(f)
    } else {
        parse(answer)
    }
}
fn effect<'a>(f: L<'a>, name: &CStr, input: L<'a>) -> Result<L<'a>> {
    let env = native(f, name, &[input])?;
    env.get(c"effects")?.for_each(|e| {
        let kind = e.get(c"kind")?;
        if kind.is_string("emit")? {
            f.catch(|| {
                f.get(c"emit")?
                    .call_plain(&[e.get(c"sessionId")?, e.get(c"event")?])
            })?;
        } else if kind.is_string("info")? {
            let logger = f.get(c"logger")?;
            let info = logger.get(c"info")?;
            if !info.nullish()? {
                info.call(logger, &[e.get(c"name")?, e.get(c"fields")?])?;
            }
        }
        Ok(())
    })?;
    let err = env.get(c"error")?;
    if err.truthy()? {
        return Err(f
            .get(c"host")?
            .get(c"AutoProviderError")?
            .construct(&[err.get(c"message")?, err.get(c"code")?])?
            .throw_error());
    }
    if env.get(c"undefined")?.truthy()? {
        undef(f)
    } else {
        env.get(c"value")
    }
}
fn synchronize<'a>(f: L<'a>, session: L<'a>, raw: L<'a>, selection: L<'a>) -> Result<()> {
    let id = session.get(c"id")?;
    let key = port(f, c"selectionKey", &[raw])?;
    let last = session.get(c"autoProviderLastRoute")?;
    let cli = home_cli(session)?;
    let step = native(
        f,
        c"syncPrepare",
        &[fields(
            f,
            &[
                ("sessionId", id),
                ("key", key),
                ("cli", cli),
                ("selection", selection),
                ("lastRoute", coalesce(last, null(f)?)?),
                (
                    "lastRouteHasSelectionKey",
                    flag(f, last.truthy()? && own(last, text(f, "selectionKey")?)?)?,
                ),
            ],
        )?],
    )?;
    if !step.truthy()? {
        return Ok(());
    }
    let action = step.get(c"action")?;
    if action.is_string("seed")? {
        let lookup = f.get(c"lastGoodRoute")?;
        let seed = if step.get(c"want")?.truthy()? && callable(lookup)? {
            f.catch(|| lookup.call_plain(&[key, id]))?
                .unwrap_or(null(f)?)
        } else {
            null(f)?
        };
        effect(
            f,
            c"syncFinishSeed",
            fields(
                f,
                &[
                    ("sessionId", id),
                    ("cli", cli),
                    ("selection", selection),
                    ("seed", seed),
                ],
            )?,
        )?;
    } else if action.is_string("legacy")? {
        let rem = or(step.get(c"candidate")?, obj(f)?)?;
        let provider_id = rem.get(c"providerId")?;
        let native_id = if cli.is_string("opencode")? {
            port(f, c"nativeOpenCodeId", &[provider_id])?
        } else {
            null(f)?
        };
        let ids = if native_id.nullish()? {
            null(f)?
        } else {
            array_of(f, &[native_id])?
        };
        let provider = get(catalog::lane(f, cli, ids)?, provider_id)?;
        let value = fields(
            f,
            &[("sessionId", id), ("found", flag(f, provider.truthy()?)?)],
        )?;
        if provider.truthy()? {
            value.set(c"providerId", provider_id)?;
            value.set(
                c"model",
                or(rem.get(c"model")?, or(provider.get(c"model")?, null(f)?)?)?,
            )?;
            value.set(
                c"choices",
                if rem.get(c"autoModel")?.truthy()? {
                    port(f, c"modelChoices", &[provider])?
                } else {
                    array(f)?
                },
            )?;
            value.set(c"lastModel", coalesce(last.optional(c"model")?, null(f)?)?)?;
        }
        effect(f, c"syncFinishLegacy", value)?;
    }
    Ok(())
}
fn availability<'a>(f: L<'a>, candidates: L<'a>, cli: L<'a>) -> Result<L<'a>> {
    let probe = f.get(c"isCliAvailable")?;
    if !callable(probe)? {
        return null(f);
    }
    let lanes = set(f)?;
    call(lanes, c"add", &[cli])?;
    candidates.for_each(|c| {
        call(lanes, c"add", &[or(c.get(c"cli")?, cli)?])?;
        Ok(())
    })?;
    let out = obj(f)?;
    lanes.for_each(|lane| out.set_key(lane, flag(f, probe.call_plain(&[lane])?.truthy()?)?))?;
    Ok(out)
}
fn enabled_turn<'a>(
    f: L<'a>,
    session: L<'a>,
    selection: L<'a>,
    routing: L<'a>,
    request: L<'a>,
) -> Result<L<'a>> {
    let handle = effect(f, c"beginTurn", request)?.get(c"handle")?;
    let t = fields(
        f,
        &[
            ("runtime", f),
            ("session", session),
            ("handle", handle),
            ("cli", request.get(c"cli")?),
            ("candidates", request.get(c"candidates")?),
        ],
    )?;
    let api = methods(
        t,
        &[
            ("initial", 0, |t, _| {
                effect(t.get(c"runtime")?, c"turnInitial", t.get(c"handle")?)
            }),
            ("failover", 2, |t, a| action(t, a, false)),
            ("prepareHandoff", 2, |t, a| action(t, a, true)),
            ("recordSuccess", 1, |t, a| {
                effect(
                    t.get(c"runtime")?,
                    c"turnRecordSuccess",
                    fields(
                        t,
                        &[
                            ("handle", t.get(c"handle")?),
                            ("attempt", coalesce(a[0], null(t)?)?),
                        ],
                    )?,
                )?;
                undef(t)
            }),
        ],
    )?;
    fields(
        f,
        &[
            ("enabled", flag(f, true)?),
            ("selection", selection),
            ("routing", routing),
            ("initial", api.get(c"initial")?),
            ("failover", api.get(c"failover")?),
            ("prepareHandoff", api.get(c"prepareHandoff")?),
            ("recordSuccess", api.get(c"recordSuccess")?),
        ],
    )?
    .freeze()
}
fn action<'a>(t: L<'a>, args: &[L<'a>], handoff: bool) -> Result<L<'a>> {
    let f = t.get(c"runtime")?;
    let request = fields(
        t,
        &[
            ("handle", t.get(c"handle")?),
            ("decision", coalesce(args[0], null(t)?)?),
            ("attempt", coalesce(args[1], null(t)?)?),
        ],
    )?;
    if !handoff {
        request.set(c"now", clock(f)?)?
    }
    let probe = f.get(c"hasLiveBackgroundTasks")?;
    let active = if callable(probe)? {
        f.catch(|| {
            probe
                .call_plain(&[t.get(c"session")?.get(c"id")?])?
                .is_true()
        })?
        .unwrap_or(true)
    } else {
        false
    };
    request.set(c"backgroundActive", flag(t, active)?)?;
    if handoff {
        request.set(
            c"availability",
            availability(f, t.get(c"candidates")?, t.get(c"cli")?)?,
        )?
    }
    effect(
        f,
        if handoff {
            c"turnPrepareHandoff"
        } else {
            c"turnFailover"
        },
        request,
    )
}
pub(super) fn execute<'a>(f: L<'a>, args: L<'a>, begin: bool) -> Result<L<'a>> {
    let session = args.get(c"session")?;
    let raw = session.optional(c"providerSelection")?;
    if !raw.truthy()? || !raw.get(c"mode")?.is_string("auto")? {
        if !begin {
            return null(f);
        }
        let id = session.optional(c"id")?;
        if id.truthy()? {
            clear_session(f, id)?;
        }
        let api = fields(
            f,
            &[
                ("enabled", flag(f, false)?),
                ("routing", null(f)?),
                (
                    "initial",
                    function(f, "initial", 0, 0, |f, _| obj(f)?.freeze())?,
                ),
                ("failover", function(f, "failover", 0, 0, |f, _| null(f))?),
                (
                    "prepareHandoff",
                    function(f, "prepareHandoff", 0, 0, |f, _| null(f))?,
                ),
                (
                    "recordSuccess",
                    function(f, "recordSuccess", 0, 0, |f, _| undef(f))?,
                ),
            ],
        )?;
        return api.freeze();
    }
    let cli = home_cli(session)?;
    let validation = validate(f, raw, cli)?;
    if !validation.get(c"ok")?.truthy()? {
        if !begin {
            return null(f);
        }
        let code = or(
            validation.get(c"code")?,
            text(f, "INVALID_AUTO_PROVIDER_CONFIG")?,
        )?;
        return Err(f
            .get(c"host")?
            .get(c"AutoProviderError")?
            .construct(&[validation.get(c"error")?, code])?
            .throw_error());
    }
    let selection = validation.get(c"value")?;
    if !begin && !selection.get(c"cliSwitch")?.truthy()? {
        return null(f);
    }
    synchronize(f, session, raw, selection)?;
    let pool = catalog::pool(
        f,
        session,
        selection,
        with_default(args.get(c"limitEntries")?, null(f)?)?,
    )?;
    let candidates = pool.get(c"candidates")?;
    let ladder = pool.get(c"ladder")?;
    let opts = if begin {
        obj(f)?
    } else {
        default_object(args.get(c"turnOptions")?)?
    };
    let background = !begin
        && (opts.get(c"bgTaskIds")?.optional(c"length")?.truthy()?
            || opts.get(c"bgToolUseIds")?.optional(c"length")?.truthy()?);
    let tiers = ladder.get(c"tiers")?;
    let id = session.get(c"id")?;
    let routing_cfg = selection.get(c"routing")?;
    let is_smart = routing_cfg.truthy()?
        && (routing_cfg.get(c"provider")?.is_string("smart")?
            || routing_cfg.get(c"tiering")?.is_string("intelligence")?);
    let wants_verdict = routing_cfg.truthy()?
        && (!is_smart || !routing_cfg.get(c"evaluator")?.is_string("local")?);
    let decision = if wants_verdict && !background {
        let r = f.get(c"routing")?;
        let verdict = call(
            r,
            c"consume",
            &[fields(
                f,
                &[
                    ("sessionId", id),
                    (
                        "text",
                        args.get(if begin { c"promptText" } else { c"text" })?,
                    ),
                ],
            )?],
        )?;
        // Aux 语义判定 verdict 直接透传给 Rust smart_routing（避免走旧 Jev resolveTier 契约）
        if is_smart && verdict.truthy()? && verdict.optional(c"source")?.is_string("aux")? {
            verdict
        } else if is_smart
            && !routing_cfg.get(c"gateway")?.truthy()?
            && !routing_cfg.get(c"endpoint")?.truthy()?
        {
            null(f)?
        } else {
            call(
                r,
                c"resolveTier",
                &[fields(
                    f,
                    &[
                        ("selection", selection),
                        ("verdict", verdict),
                        ("tiers", or(tiers, undef(f)?)?),
                    ],
                )?],
            )?
        }
    } else {
        null(f)?
    };
    let prompt_text = coalesce(
        args.get(if begin { c"promptText" } else { c"text" })?,
        text(f, "")?,
    )?;
    let request = fields(
        f,
        &[
            ("sessionId", id),
            ("cli", cli),
            ("selection", selection),
            ("candidates", candidates),
            ("ladder", tiers),
            ("promptText", prompt_text),
            ("now", clock(f)?),
            (
                "byPrice",
                flag(f, ladder.get(c"byPrice")?.is_true()? || tiers.truthy()?)?,
            ),
            (
                "priceTiered",
                flag(f, tiers.is_array()? && length(tiers)? > 0)?,
            ),
            ("routingDecision", decision),
        ],
    )?;
    if begin {
        request.set(c"turnId", args.get(c"turnId")?)?;
        enabled_turn(f, session, selection, decision, request)
    } else {
        request.set(
            c"originContinue",
            flag(f, opts.get(c"originContinue")?.truthy()?)?,
        )?;
        request.set(
            c"directUserInput",
            flag(f, opts.get(c"directUserInput")?.truthy()?)?,
        )?;
        request.set(
            c"requestId",
            or(
                opts.get(c"clientMsgId")?,
                or(
                    opts.get(c"deliveryId")?,
                    or(opts.get(c"requestId")?, null(f)?)?,
                )?,
            )?,
        )?;
        request.set(c"backgroundNotification", flag(f, background)?)?;
        request.set(c"availability", availability(f, candidates, cli)?)?;
        effect(f, c"planTurn", request)
    }
}
pub(super) fn read_state<'a>(f: L<'a>, name: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    let value = native(f, name, args)?;
    if value.truthy()? {
        value.freeze()
    } else {
        null(f)
    }
}

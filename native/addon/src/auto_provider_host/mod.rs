//! Host integration for the Rust routing kernel. The same live catalog, quota
//! guard and stream sinks are used by synchronous turns and snapshot planning.
use crate::event_push_ports::util::*;
use napi_derive::napi;
use std::ffi::CStr;
mod catalog;
mod turn;
fn port<'a>(f: L<'a>, name: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    f.get(c"host")?.get(name)?.call_plain(args)
}
fn clock(f: L<'_>) -> Result<L<'_>> {
    num(f, now(f)?.explicit_number()?)
}
fn home_cli(session: L<'_>) -> Result<L<'_>> {
    or(session.get(c"cli")?, text(session, "claude")?)
}
fn validate<'a>(f: L<'a>, raw: L<'a>, cli: L<'a>) -> Result<L<'a>> {
    port(
        f,
        c"validateProviderSelection",
        &[
            raw,
            fields(f, &[("cli", cli), ("providers", f.get(c"providers")?)])?,
        ],
    )
}
fn clear_session<'a>(f: L<'a>, id: L<'a>) -> Result<L<'a>> {
    call(f.get(c"state")?, c"clearSession", &[id])?;
    call(f.get(c"routing")?, c"clearSession", &[id])?;
    undef(f)
}
fn retry<'a>(f: L<'a>, session: L<'a>, entries: L<'a>) -> Result<L<'a>> {
    let raw = session.optional(c"providerSelection")?;
    if !raw.truthy()? || !raw.get(c"mode")?.is_string("auto")? {
        return null(f);
    }
    let cli = home_cli(session)?;
    let Some(valid) = f.catch(|| validate(f, raw, cli))? else {
        return null(f);
    };
    if !valid.get(c"ok")?.truthy()? {
        return null(f);
    }
    let pool = catalog::pool(f, session, valid.get(c"value")?, entries)?;
    let candidates = array(f)?;
    pool.get(c"candidates")?.for_each(|c| {
        let entry = catalog::entry(f, c.get(c"provider")?, entries)?;
        let candidate = pick(c, &[c"cli", c"enabled", c"limitState"])?;
        candidate.set(c"summary", or(entry.optional(c"summary")?, null(f)?)?)?;
        push(candidates, candidate)
    })?;
    parse(port(
        f,
        c"retryNotBefore",
        &[fields(
            f,
            &[("cli", cli), ("now", clock(f)?), ("candidates", candidates)],
        )?],
    )?)
}
fn entries(f: L<'_>) -> Result<L<'_>> {
    async_result(f, || {
        let cache = f.get(c"limitCache")?;
        if !cache.truthy()? {
            return null(f);
        }
        if !callable(cache.get(c"snapshot")?)? {
            return Err(error_value(f, "provider limit snapshot unavailable")?.throw_error());
        }
        then(call(cache, c"snapshot", &[])?, f, |f, a| {
            let entries = a[0].optional(c"entries")?;
            if !entries.truthy()? {
                return Err(error_value(f, "provider limit snapshot unavailable")?.throw_error());
            }
            let guard = f.get(c"quotaGuard")?;
            if guard.truthy()? && !callable(guard.get(c"checkEntry")?)? {
                return Err(
                    error_value(f, "quota guard cannot evaluate a committed snapshot")?
                        .throw_error(),
                );
            }
            Ok(entries)
        })
    })
}
fn snapshot_turn<'a>(f: L<'a>, args: L<'a>, begin: bool) -> Result<L<'a>> {
    async_result(f, || {
        let st = fields(
            f,
            &[
                ("owner", f),
                ("args", args),
                ("signature", stringify(args.get(c"session")?)?),
                ("begin", flag(f, begin)?),
            ],
        )?;
        then(entries(f)?, st, |st, a| {
            let args = st.get(c"args")?;
            if !stringify(args.get(c"session")?)?.equals(st.get(c"signature")?)? {
                return Err(
                    error_value(st, "provider selection changed while reading quota")?
                        .throw_error(),
                );
            }
            turn::execute(
                st.get(c"owner")?,
                copy(args, &[("limitEntries", a[0])])?,
                st.get(c"begin")?.is_true()?,
            )
        })
    })
}
fn runtime<'a>(h: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let o = default_object(options)?;
    let providers = o.get(c"providers")?;
    if !providers.truthy()?
        || !callable(providers.get(c"listProviders")?)?
        || !callable(providers.get(c"appTypeForCli")?)?
    {
        return Err(h.type_error("[auto-provider] providers catalog is required"));
    }
    let emit = callable_default(o.get(c"emit")?, function(h, "emit", 0, 0, |h, _| undef(h))?)?;
    let logger = or(o.get(c"logger")?, obj(h)?)?;
    let last = o.get(c"lastGoodRoute")?;
    let guard = o.get(c"quotaGuard")?;
    let stale = o.get(c"limitCacheStaleMs")?.explicit_number()?;
    let stale = if stale.is_nan() || stale == 0. {
        h.get(c"staleDefault")?.explicit_number()?
    } else {
        stale
    };
    let f = fields(
        h,
        &[
            ("host", h),
            ("providers", providers),
            ("limitCache", o.get(c"providerLimitCache")?),
            (
                "quotaGuard",
                if guard.truthy()? && callable(guard.get(c"check")?)? {
                    guard
                } else {
                    null(h)?
                },
            ),
            ("staleAfterMs", num(h, 1000f64.max(stale))?),
            (
                "now",
                callable_default(o.get(c"now")?, h.global()?.get(c"Date")?.get(c"now")?)?,
            ),
            ("emit", emit),
            ("logger", logger),
            ("hasLiveBackgroundTasks", o.get(c"hasLiveBackgroundTasks")?),
            ("isCliAvailable", o.get(c"isCliAvailable")?),
            (
                "lastGoodRoute",
                if callable(last)? {
                    last
                } else {
                    o.get(c"emit")?.optional(c"lastGoodRoute")?
                },
            ),
            ("priceTable", o.get(c"priceTable")?),
        ],
    )?;
    let routing = o.get(c"routing")?;
    let routing = if routing.truthy()? {
        routing
    } else {
        let resolve = function(f, "resolveLadder", 1, 1, |f, a| {
            catalog::pool(
                f,
                a[0].get(c"session")?,
                a[0].get(c"selection")?,
                with_default(a[0].get(c"limitEntries")?, null(f)?)?,
            )?
            .get(c"ladder")?
            .get(c"tiers")
        })?;
        port(
            f,
            c"createRouting",
            &[fields(
                f,
                &[
                    ("logger", logger),
                    ("fetchImpl", o.get(c"fetchImpl")?),
                    ("resolveApiKey", o.get(c"resolveApiKey")?),
                    ("ttlMs", o.get(c"routingTtlMs")?),
                    ("resolveLadder", resolve),
                    ("getAuxQueue", o.get(c"getAuxQueue")?),
                ],
            )?],
        )?
    };
    f.set(c"routing", routing)?;
    f.set(c"state", h.get(c"RustAutoProviderRuntime")?.construct(&[])?)?;
    let admission = |prepare| {
        port(
            f,
            c"createRoutingAdmissionPhase",
            &[fields(f, &[("prepareTurn", prepare), ("broadcast", emit)])?],
        )
    };
    let sync = admission(routing.get(c"prepareTurn")?)?;
    let with_entries = function(f, "prepareTurn", 1, 1, |f, a| {
        async_result(f, || {
            let st = fields(f, &[("routing", f.get(c"routing")?), ("args", a[0])])?;
            then(entries(f)?, st, |st, a| {
                call(
                    st.get(c"routing")?,
                    c"prepareTurn",
                    &[copy(st.get(c"args")?, &[("limitEntries", a[0])])?],
                )
            })
        })
    })?;
    f.set(c"prepareWithSnapshot", admission(with_entries)?)?;
    let api = defaulted_methods(
        f,
        &[
            ("beginTurn", 1, 1, |f, a| turn::execute(f, a[0], true)),
            ("beginTurnAsync", 1, 1, |f, a| snapshot_turn(f, a[0], true)),
            ("clearSession", 1, 1, |f, a| clear_session(f, a[0])),
            ("pendingCliSwitch", 2, 2, |f, a| {
                turn::read_state(
                    f,
                    c"pendingCliSwitch",
                    &[a[0], or(a[1], text(f, "claude")?)?],
                )
            }),
            ("planTurn", 0, 1, |f, a| {
                turn::execute(f, default_object(a[0])?, false)
            }),
            ("planTurnAsync", 1, 1, |f, a| snapshot_turn(f, a[0], false)),
            ("prepareAdmissionAsync", 1, 1, |f, a| {
                let session = a[0].optional(c"session")?;
                let raw_sel = session.optional(c"providerSelection")?;
                let routing = raw_sel.optional(c"routing")?;
                if !routing.truthy()? {
                    return null(f);
                }
                let prompt = coalesce(a[0].get(c"text")?, text(f, "")?)?;
                if !call(string(prompt)?, c"trim", &[])?.truthy()? {
                    return null(f);
                }
                let is_smart = routing.get(c"provider")?.is_string("smart")?
                    || routing.get(c"tiering")?.is_string("intelligence")?;
                if is_smart {
                    let has_gateway =
                        routing.get(c"gateway")?.truthy()? || routing.get(c"endpoint")?.truthy()?;
                    let eval_val = routing.get(c"evaluator")?;
                    if eval_val.is_string("local")? {
                        return null(f);
                    }
                    let use_jev =
                        eval_val.is_string("jev")? || (eval_val.nullish()? && has_gateway);
                    if !use_jev {
                        // 默认 Aux 模式：先查 24h Prompt Cache 锁定状态与寒暄短路，锁内免调 Aux
                        let check_req = fields(
                            f,
                            &[
                                (
                                    "sessionId",
                                    coalesce(session.optional(c"id")?, text(f, "")?)?,
                                ),
                                ("selection", raw_sel),
                                ("promptText", prompt),
                                ("now", clock(f)?),
                                (
                                    "lastRoute",
                                    coalesce(
                                        session.optional(c"autoProviderLastRoute")?,
                                        null(f)?,
                                    )?,
                                ),
                            ],
                        )?;
                        let needed = call(f.get(c"state")?, c"needsSmartEval", &[check_req])?;
                        if !needed.truthy()? {
                            return null(f);
                        }
                        let raw_notes =
                            call(f.get(c"state")?, c"healthContextNotes", &[clock(f)?])?;
                        let notes = json_call(raw_notes, c"parse", raw_notes)?;
                        let enriched = copy(a[0], &[("routeHealthNotes", notes)])?;
                        return f.get(c"prepareWithSnapshot")?.call_plain(&[enriched]);
                    }
                }
                f.get(c"prepareWithSnapshot")?.call_plain(&[a[0]])
            }),
            ("prepareTurn", 1, 1, |f, a| {
                call(f.get(c"routing")?, c"prepareTurn", a)
            }),
            ("retryNotBefore", 1, 2, |f, a| {
                retry(f, a[0], with_default(a[1], null(f)?)?)
            }),
            ("retryNotBeforeAsync", 1, 1, |f, a| {
                async_result(f, || {
                    let st = fields(f, &[("owner", f), ("session", a[0])])?;
                    then(entries(f)?, st, |st, a| {
                        retry(st.get(c"owner")?, st.get(c"session")?, a[0])
                    })
                })
            }),
            ("snapshot", 1, 1, |f, a| turn::read_state(f, c"snapshot", a)),
        ],
    )?;
    api.set(c"prepareAdmission", sync)?;
    api.freeze()
}
#[napi]
pub fn auto_provider_host(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let h = L::new(&env, ports);
    Ok(function(h, "createAutoProviderRuntime", 0, 1, |h, a| {
        runtime(h, a[0])
    })?
    .raw())
}

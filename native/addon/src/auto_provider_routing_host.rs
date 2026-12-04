//! Difficulty routing admission and single-flight lifecycle; kernels retain verdict ownership.
use crate::host_api::*;
use napi_derive::napi;
use std::ffi::CStr;
fn native<'a>(p: L<'a>, key: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    call(p.get(c"native")?, key, args)
}
fn parse(v: L<'_>) -> Result<L<'_>> {
    json_call(v, c"parse", v)
}
fn nullable(v: L<'_>) -> Result<L<'_>> {
    if v.nullish()? {
        null(v)
    } else {
        Ok(v)
    }
}
fn hash<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    native(p, c"autoProviderTextHash", &[nullable(a[0])?])
}
fn key<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let result = call(
        p.get(c"vault")?,
        c"reveal",
        &[
            a[0],
            fields(p, &[("source", text(p, "auto_provider_routing")?)])?,
        ],
    )?;
    let entry = result.optional(c"entry")?;
    if entry.truthy()? {
        entry.get(c"value")
    } else {
        null(p)
    }
}
fn remember<'a>(frame: L<'a>, verdict: L<'a>) -> Result<L<'a>> {
    let s = frame.get(c"state")?;
    let stamp = s.get(c"now")?.call_plain(&[])?;
    call(
        s.get(c"store")?,
        c"remember",
        &[fields(
            s,
            &[
                ("sessionId", frame.get(c"sessionId")?),
                ("hash", frame.get(c"hash")?),
                ("verdict", verdict),
                ("now", num(s, stamp.explicit_number()?)?),
            ],
        )?],
    )?;
    Ok(verdict)
}
fn routing<'a>(s: L<'a>, session: L<'a>, providers: L<'a>) -> Result<L<'a>> {
    let raw = session.optional(c"providerSelection")?;
    if !raw.truthy()? || !raw.get(c"mode")?.is_string("auto")? || !raw.get(c"routing")?.truthy()? {
        return null(s);
    }
    let context = fields(
        s,
        &[
            ("cli", fallback(session.optional(c"cli")?, "claude".into())?),
            (
                "providers",
                if providers.truthy()? {
                    providers
                } else {
                    undef(s)?
                },
            ),
        ],
    )?;
    let validated = call(
        s.get(c"api")?,
        c"validateProviderSelection",
        &[raw, context],
    )?;
    if !validated.get(c"ok")?.truthy()? || !validated.get(c"value")?.get(c"routing")?.truthy()? {
        return null(s);
    }
    fields(
        s,
        &[
            ("selection", validated.get(c"value")?),
            ("routing", validated.get(c"value")?.get(c"routing")?),
        ],
    )
}
fn aux_fallback<'a>(s: L<'a>, code: &str, latency_ms: f64) -> Result<L<'a>> {
    fields(
        s,
        &[
            ("ok", flag(s, false)?),
            ("source", text(s, "aux")?),
            ("code", text(s, code)?),
            ("latencyMs", num(s, latency_ms)?),
        ],
    )?
    .freeze()
}

fn prepare_aux<'a>(
    s: L<'a>,
    sid: L<'a>,
    hash: L<'a>,
    message: L<'a>,
    selection: L<'a>,
    config: L<'a>,
    inflight: L<'a>,
    health_notes: L<'a>,
    cli: L<'a>,
) -> Result<L<'a>> {
    let built = parse(native(
        s.get(c"api")?,
        c"smartRoutingBuildAuxPrompt",
        &[fields(
            s,
            &[
                ("text", message),
                ("cli", nullable(cli)?),
                ("candidates", nullable(selection.optional(c"candidates")?)?),
                ("preference", nullable(config.optional(c"preference")?)?),
                (
                    "allowAutoEffort",
                    flag(s, !config.optional(c"allowAutoEffort")?.is_false()?)?,
                ),
                ("routeHealthNotes", nullable(health_notes)?),
            ],
        )?],
    )?)?;
    if built.get(c"shortCircuit")?.truthy()? {
        return null(s);
    }
    let started = s.get(c"now")?.call_plain(&[])?.explicit_number()?;
    let frame = fields(
        s,
        &[
            ("state", s),
            ("sessionId", sid),
            ("hash", hash),
            ("started", num(s, started)?),
            ("timer", null(s)?),
        ],
    )?;
    let getter = s.get(c"getAuxQueue")?;
    let queue = if callable(getter)? {
        s.catch(|| getter.call_plain(&[]))?.unwrap_or(null(s)?)
    } else {
        null(s)?
    };
    if !queue.truthy()? || !callable(queue.optional(c"enqueue")?)? {
        let verdict = aux_fallback(s, "aux_unconfigured", 0.0)?;
        remember(frame, verdict)?;
        let promise_ctor = s.global()?.get(c"Promise")?;
        return call(promise_ctor, c"resolve", &[verdict]);
    }
    let timeout_ms = config
        .optional(c"auxTimeoutMs")?
        .number()
        .ok()
        .filter(|n| n.is_finite() && *n >= 500.0 && *n <= 10_000.0)
        .unwrap_or(2500.0);
    let request = fields(
        s,
        &[
            ("type", text(s, "smart_route_eval")?),
            ("systemPrompt", built.get(c"systemPrompt")?),
            ("prompt", built.get(c"prompt")?),
            (
                "meta",
                fields(
                    s,
                    &[
                        ("timeout", num(s, timeout_ms)?),
                        ("maxTokens", num(s, 384.0)?),
                        ("interactive", flag(s, true)?),
                        ("sessionId", sid),
                    ],
                )?,
            ),
        ],
    )?;
    let work = call(queue, c"enqueue", &[request])?;
    let timeout_frame = fields(
        s,
        &[("frame", frame), ("delay", num(s, timeout_ms + 150.0)?)],
    )?;
    let timeout_promise = s.global()?.get(c"Promise")?.construct(&[function(
        timeout_frame,
        "auxTimeout",
        1,
        1,
        |tf, a| {
            let resolve = a[0];
            let on_timeout = function(resolve, "fire", 0, 0, |res, _| {
                res.call_plain(&[fields(res, &[("__auxTimeout", flag(res, true)?)])?])?;
                undef(res)
            })?;
            let set_timeout = tf.global()?.get(c"setTimeout")?;
            let timer = set_timeout.call_plain(&[on_timeout, tf.get(c"delay")?])?;
            let unref = timer.optional(c"unref")?;
            if callable(unref)? {
                let _ = tf.catch(|| unref.call(timer, &[]));
            }
            tf.get(c"frame")?.set(c"timer", timer)?;
            undef(tf)
        },
    )?])?;
    let promise_ctor = s.global()?.get(c"Promise")?;
    let pair = array(s)?;
    call(pair, c"push", &[work, timeout_promise])?;
    let raced = call(promise_ctor, c"race", &[pair])?;
    let result = then(raced, frame, |f, a| {
        let elapsed = (f
            .get(c"state")?
            .get(c"now")?
            .call_plain(&[])?
            .explicit_number()?
            - f.get(c"started")?.explicit_number()?)
        .max(0.0);
        let ans = a[0];
        if ans.truthy()? && ans.optional(c"__auxTimeout")?.truthy()? {
            let verdict = aux_fallback(f, "aux_timeout", elapsed)?;
            return remember(f, verdict);
        }
        if ans.truthy()? && ans.optional(c"cancelled")?.truthy()? {
            let verdict = aux_fallback(f, "aux_cancelled", elapsed)?;
            return remember(f, verdict);
        }
        let raw_text = if ans.kind()? == sys::ValueType::napi_string {
            ans
        } else if ans.truthy()? {
            let t = ans.optional(c"text")?;
            if t.truthy()? {
                string(t)?
            } else {
                let r = ans.optional(c"result")?;
                if r.truthy()? {
                    string(r)?
                } else {
                    text(f, "")?
                }
            }
        } else {
            text(f, "")?
        };
        let parsed = parse(native(
            f.get(c"state")?.get(c"api")?,
            c"smartRoutingParseAuxVerdict",
            &[raw_text, num(f, elapsed)?],
        )?)?;
        let verdict = parsed.freeze()?;
        remember(f, verdict)
    })?;
    let result = recover(result, frame, |f, _| {
        let elapsed = (f
            .get(c"state")?
            .get(c"now")?
            .call_plain(&[])?
            .explicit_number()?
            - f.get(c"started")?.explicit_number()?)
        .max(0.0);
        let verdict = aux_fallback(f, "aux_request_failed", elapsed)?;
        remember(f, verdict)
    })?;
    let promise = call(
        result,
        c"finally",
        &[function(frame, "completeAux", 0, 0, |f, _| {
            let timer = f.get(c"timer")?;
            if timer.truthy()? {
                let clear = f.global()?.get(c"clearTimeout")?;
                if callable(clear)? {
                    let _ = f.catch(|| clear.call_plain(&[timer]));
                }
            }
            let map = f.get(c"state")?.get(c"inflight")?;
            let sid = f.get(c"sessionId")?;
            let current = call(map, c"get", &[sid])?;
            if current.truthy()? && current.get(c"promise")?.equals(f.get(c"promise")?)? {
                call(map, c"delete", &[sid])?;
            }
            undef(f)
        })?],
    )?;
    frame.set(c"promise", promise)?;
    call(
        inflight,
        c"set",
        &[sid, fields(s, &[("hash", hash), ("promise", promise)])?],
    )?;
    while inflight.get(c"size")?.number()? > s.get(c"store")?.get(c"maxEntries")?.number()? {
        let first = call(call(inflight, c"keys", &[])?, c"next", &[])?.get(c"value")?;
        call(inflight, c"delete", &[first])?;
    }
    Ok(promise)
}

fn prepare<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let o = default_object(a[0])?;
    let session = o.get(c"session")?;
    let message = o.get(c"text")?;
    let providers = o.get(c"providers")?;
    let scope = match routing(s, session, providers) {
        Ok(v) => v,
        Err(e) => {
            let e = s.exception_value()?.unwrap_or(error_value(s, &e.reason)?);
            let logger = s.get(c"logger")?;
            if callable(logger.get(c"warn")?)? {
                call(
                    logger,
                    c"warn",
                    &[
                        text(s, "auto_provider_routing_prepare_failed")?,
                        fields(
                            s,
                            &[
                                ("sessionId", fallback(session.optional(c"id")?, V::Null)?),
                                (
                                    "code",
                                    fallback(
                                        e.optional(c"code")?,
                                        "routing_prepare_failed".into(),
                                    )?,
                                ),
                            ],
                        )?,
                    ],
                )?;
            }
            return null(s);
        }
    };
    let value = if message.nullish()? {
        text(s, "")?
    } else {
        string(message)?
    };
    if !scope.truthy()? || !call(value, c"trim", &[])?.truthy()? {
        return null(s);
    }
    let sid = session.get(c"id")?;
    let hash = hash(s.get(c"api")?, &mut [message])?;
    let inflight = s.get(c"inflight")?;
    let existing = call(inflight, c"get", &[sid])?;
    if existing.truthy()? && existing.get(c"hash")?.equals(hash)? {
        return existing.get(c"promise");
    }
    let config = scope.get(c"routing")?;
    let is_smart = config.get(c"provider")?.is_string("smart")?
        || config.get(c"tiering")?.is_string("intelligence")?;
    if is_smart {
        let eval_val = config.get(c"evaluator")?;
        if eval_val.is_string("local")? {
            return null(s);
        }
        let has_gateway = config.get(c"gateway")?.truthy()? || config.get(c"endpoint")?.truthy()?;
        let use_jev = eval_val.is_string("jev")? || (eval_val.nullish()? && has_gateway);
        if !use_jev {
            return prepare_aux(
                s,
                sid,
                hash,
                message,
                scope.get(c"selection")?,
                config,
                inflight,
                o.optional(c"routeHealthNotes")?,
                session.optional(c"cli")?,
            );
        }
    }
    let mut tiers = config.get(c"tiers")?;
    if is_smart {
        tiers = array(s)?;
        for tier in multicc_core::provider_misc::JEV_ASSESSMENT_TIERS {
            call(tiers, c"push", &[text(s, tier)?])?;
        }
    } else if config.get(c"tiering")?.is_string("price")? {
        let resolver = s.get(c"resolveLadder")?;
        tiers = if callable(resolver)? {
            s.catch(|| {
                resolver.call_plain(&[fields(
                    s,
                    &[
                        ("session", session),
                        ("selection", scope.get(c"selection")?),
                        ("providers", providers),
                        (
                            "limitEntries",
                            with_default(o.get(c"limitEntries")?, null(s)?)?,
                        ),
                    ],
                )?])
            })?
            .unwrap_or(array(s)?)
        } else {
            array(s)?
        };
        if !tiers.is_array()? || tiers.get(c"length")?.number()? < 2. {
            return null(s);
        }
    }
    let target = call(s.get(c"api")?, c"jevTarget", &[config])?;
    let input = fields(
        s,
        &[
            ("text", message),
            ("tiers", tiers),
            ("apiKeyName", target.get(c"apiKeyName")?),
            ("endpoint", target.get(c"endpoint")?),
            ("escalation", config.get(c"escalation")?),
            ("timeoutMs", config.get(c"timeoutMs")?),
            ("model", target.get(c"model")?),
            ("context", o.get(c"context")?),
        ],
    )?;
    let frame = fields(
        s,
        &[
            ("state", s),
            ("sessionId", sid),
            ("hash", hash),
            ("input", input),
        ],
    )?;
    let result = call(
        s.get(c"api")?.get(c"secretAudit")?,
        c"withContext",
        &[
            fields(
                s,
                &[
                    ("sessionId", sid),
                    ("taskId", session.get(c"taskBoundTaskId")?),
                ],
            )?,
            function(frame, "classify", 0, 0, |f, _| {
                call(
                    f.get(c"state")?.get(c"jev")?,
                    c"classify",
                    &[f.get(c"input")?],
                )
            })?,
        ],
    )?;
    let result = then(result, frame, |f, a| remember(f, a[0]))?;
    let result = recover(result, frame, |f, a| {
        let detail = string(fallback(a[0].optional(c"message")?, "".into())?)?;
        let verdict = fields(
            f,
            &[
                ("ok", flag(f, false)?),
                ("code", text(f, "jev_client_failed")?),
                (
                    "detail",
                    call(detail, c"slice", &[num(f, 0.)?, num(f, 200.)?])?,
                ),
            ],
        )?
        .freeze()?;
        remember(f, verdict)
    })?;
    let promise = call(
        result,
        c"finally",
        &[function(frame, "complete", 0, 0, |f, _| {
            let map = f.get(c"state")?.get(c"inflight")?;
            let sid = f.get(c"sessionId")?;
            let current = call(map, c"get", &[sid])?;
            if current.truthy()? && current.get(c"promise")?.equals(f.get(c"promise")?)? {
                call(map, c"delete", &[sid])?;
            }
            undef(f)
        })?],
    )?;
    frame.set(c"promise", promise)?;
    call(
        inflight,
        c"set",
        &[sid, fields(s, &[("hash", hash), ("promise", promise)])?],
    )?;
    while inflight.get(c"size")?.number()? > s.get(c"store")?.get(c"maxEntries")?.number()? {
        let first = call(call(inflight, c"keys", &[])?, c"next", &[])?.get(c"value")?;
        call(inflight, c"delete", &[first])?;
    }
    Ok(promise)
}
fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let o = default_object(a[0])?;
    let store = p
        .get(c"native")?
        .get(c"RustAutoProviderRouting")?
        .construct(&[pick(o, &[c"ttlMs", c"maxEntries"])?])?;
    let logger = o.get(c"logger")?;
    let logger = if logger.truthy()? {
        logger
    } else {
        methods(
            p,
            &[("info", 0, |p, _| undef(p)), ("warn", 0, |p, _| undef(p))],
        )?
    };
    let now = o.get(c"now")?;
    let now = if callable(now)? {
        now
    } else {
        p.global()?.get(c"Date")?.get(c"now")?
    };
    let api_key = o.get(c"resolveApiKey")?;
    let api_key = if api_key.truthy()? {
        api_key
    } else {
        function(p, "defaultApiKeyResolver", 1, 1, key)?
    };
    let jev = o.get(c"jev")?;
    let jev = if jev.truthy()? {
        jev
    } else {
        call(
            p,
            c"createJevClient",
            &[fields(
                p,
                &[
                    ("fetchImpl", o.get(c"fetchImpl")?),
                    ("resolveApiKey", api_key),
                    ("logger", logger),
                ],
            )?],
        )?
    };
    let s = fields(
        p,
        &[
            ("api", p),
            ("store", store),
            ("now", now),
            ("logger", logger),
            ("jev", jev),
            ("getAuxQueue", o.get(c"getAuxQueue")?),
            ("resolveLadder", o.get(c"resolveLadder")?),
            ("inflight", p.global()?.get(c"Map")?.construct(&[])?),
        ],
    )?;
    let api = defaulted_methods(
        s,
        &[
            ("prepareTurn", 0, 1, prepare),
            ("consume", 0, 1, |s, a| {
                let o = default_object(a[0])?;
                parse(call(
                    s.get(c"store")?,
                    c"consume",
                    &[fields(
                        s,
                        &[
                            ("sessionId", o.get(c"sessionId")?),
                            ("text", nullable(o.get(c"text")?)?),
                            (
                                "now",
                                num(s, s.get(c"now")?.call_plain(&[])?.explicit_number()?)?,
                            ),
                        ],
                    )?],
                )?)
            }),
            ("resolveTier", 0, 1, |s, a| {
                let o = default_object(a[0])?;
                let req = fields(s, &[])?;
                for k in [c"selection", c"verdict", c"tiers"] {
                    req.set(k, nullable(o.get(k)?)?)?;
                }
                let v = parse(native(s.get(c"api")?, c"autoProviderResolveTier", &[req])?)?;
                if v.nullish()? {
                    null(s)
                } else {
                    v.freeze()
                }
            }),
            ("clearSession", 1, 1, |s, a| {
                call(s.get(c"store")?, c"clearSession", &[a[0]])?;
                call(s.get(c"inflight")?, c"delete", &[a[0]])?;
                undef(s)
            }),
            ("size", 0, 0, |s, _| s.get(c"store")?.get(c"size")),
        ],
    )?;
    api.set(c"jev", jev)?;
    Ok(api.freeze()?)
}
#[napi]
pub fn auto_provider_routing_host_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let api = defaulted_methods(
        p,
        &[
            ("createAutoProviderRouting", 0, 1, create),
            ("defaultApiKeyResolver", 1, 1, key),
            ("textHash", 1, 1, hash),
            ("unknownTier", 2, 2, |p, a| {
                parse(native(
                    p,
                    c"autoProviderUnknownTier",
                    &[nullable(a[0])?, nullable(a[1])?],
                )?)?
                .freeze()
            }),
        ],
    )?;
    api.set(
        c"DEFAULT_TTL_MS",
        num(
            p,
            multicc_core::auto_provider_routing::DEFAULT_TTL_MS as f64,
        )?,
    )?;
    Ok(api.raw())
}

//! Legacy and CPR own separate effects. Only the three read-only projections run in shadow.
use super::*;
use std::ffi::CStr;

#[napi]
pub fn provider_router_port_api(
    env: napi::Env,
    ports: napi::bindgen_prelude::Unknown<'_>,
) -> Result<sys::napi_value> {
    let ports = L::new(&env, ports);
    let state = fields(ports, &[("ports", ports)])?;
    let api = defaulted_methods(
        state,
        &[
            ("createProviderRouterPort", 0, 1, |s, a| {
                create(s, default_object(a[0])?)
            }),
            ("validateRouterContract", 1, 1, |s, a| {
                contract::validate(s, a[0])
            }),
            ("redactForDiagnostics", 2, 2, |s, a| {
                diagnostics::redact(s, a[0], a[1])
            }),
            ("diffValues", 2, 4, |s, a| {
                let prefix = with_default(a[2], text(s, "$")?)?;
                let out = with_default(a[3], array(s)?)?;
                diagnostics::diff(s, a[0], a[1], prefix, out)
            }),
        ],
    )?;
    api.set(c"PORT_API_VERSION", text(ports, "1.0.0")?)?;
    api.set(
        c"PORT_MODES",
        freeze(strings(ports, &["legacy", "shadow", "cpr"])?)?,
    )?;
    api.set(c"REQUIRED_CAPABILITIES", contract::required(ports)?)?;
    api.set(c"ProviderRouterPortError", ports.get(c"PortError")?)?;
    Ok(api.raw())
}
pub(super) fn method<'a>(p: L<'a>, target: L<'a>, key: &CStr, label: &str) -> Result<L<'a>> {
    let f = target.optional(key)?;
    if !callable(f)? {
        return contract::fail(
            p,
            &format!("{label}.{} is not available", key.to_string_lossy()),
            "PROVIDER_ROUTER_METHOD_UNAVAILABLE",
        );
    }
    call(f, c"bind", &[target])
}
pub(super) fn optional_fn(v: L<'_>) -> Result<L<'_>> {
    if callable(v)? {
        Ok(v)
    } else {
        null(v)
    }
}
fn create<'a>(p: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let mode = normalized(or(options.get(c"mode")?, text(p, "")?)?)?;
    if !matches!(s(mode)?.as_str(), "legacy" | "shadow" | "cpr") {
        return contract::fail(
            p,
            "mode must be legacy, shadow, or cpr",
            "PROVIDER_ROUTER_MODE_INVALID",
        );
    }
    let legacy = or(options.get(c"legacy")?, null(p)?)?;
    let router = or(options.get(c"router")?, null(p)?)?;
    let (negotiated, paths) = if eq(mode, "legacy")? {
        if !legacy.truthy()? {
            return contract::fail(
                p,
                "legacy adapter is required",
                "LEGACY_PROVIDER_ROUTER_MISSING",
            );
        }
        (null(p)?, null(p)?)
    } else {
        let negotiated = contract::validate(p, router)?;
        let paths = contract::embedding(p, options.get(c"embeddingPaths")?)?;
        if !callable(options.get(c"providerStore")?.optional(c"getProvider")?)? {
            return contract::fail(
                p,
                "providerStore.getProvider is required",
                "CPR_PROVIDER_STORE_REQUIRED",
            );
        }
        if eq(mode, "shadow")? && !legacy.truthy()? {
            return contract::fail(
                p,
                "shadow mode requires a legacy adapter",
                "LEGACY_PROVIDER_ROUTER_MISSING",
            );
        }
        (negotiated, paths)
    };
    let logger = options.get(c"logger")?;
    let logger = if callable(logger.optional(c"debug")?)? {
        logger
    } else {
        null(p)?
    };
    let state = fields(
        p,
        &[
            ("ports", root(p)?),
            ("mode", mode),
            ("legacy", legacy),
            ("router", router),
            ("paths", paths),
            ("store", or(options.get(c"providerStore")?, null(p)?)?),
            ("onDiff", optional_fn(options.get(c"onShadowDiff")?)?),
            ("logger", logger),
        ],
    )?;
    let out = defaulted_methods(
        state,
        &[
            ("resolveSpawn", 1, 1, |p, a| {
                query(p, Query::Spawn, assert_binding(p, a[0])?, undef(p)?)
            }),
            ("resolveWireModel", 1, 2, |p, a| {
                query(p, Query::Model, a[0], default_object(a[1])?)
            }),
            ("providerSummary", 2, 2, |p, a| {
                query(p, Query::Summary, a[0], a[1])
            }),
            ("buildChildEnv", 2, 3, |p, a| {
                child(p, a[0], a[1], default_object(a[2])?)
            }),
            ("normalizeUsage", 1, 2, |p, a| usage(p, a[0], a[1])),
            ("mountProtocolProxies", 1, 2, |p, a| {
                mount::protocols(p, a[0], default_object(a[1])?)
            }),
        ],
    )?;
    out.set(c"apiVersion", text(p, "1.0.0")?)?;
    out.set(c"mode", mode)?;
    out.set(
        c"routerApiVersion",
        if negotiated.truthy()? {
            negotiated.get(c"apiVersion")?
        } else {
            negotiated
        },
    )?;
    out.set(
        c"routerCapabilities",
        if negotiated.truthy()? {
            negotiated.get(c"capabilities")?
        } else {
            negotiated
        },
    )?;
    out.set(
        c"createBinding",
        root(p)?
            .get(c"providerBinding")?
            .get(c"createProviderBinding")?,
    )?;
    freeze(out)
}
fn assert_binding<'a>(p: L<'a>, v: L<'a>) -> Result<L<'a>> {
    call(
        root(p)?.get(c"providerBinding")?,
        c"assertProviderBinding",
        &[v],
    )
}
fn router_input<'a>(p: L<'a>, v: L<'a>) -> Result<L<'a>> {
    let v = assert_binding(p, v)?;
    let paths = p.get(c"paths")?;
    fields(
        p,
        &[
            ("cli", v.get(c"cli")?),
            ("providerId", v.get(c"providerId")?),
            ("model", v.get(c"model")?),
            ("store", p.get(c"store")?),
            ("paths", paths.get(c"cprPaths")?),
            ("cprHome", paths.get(c"cprPaths")?.get(c"home")?),
            ("codexHomesDir", paths.get(c"codexHomesDir")?),
        ],
    )
}
fn view<'a>(p: L<'a>, v: L<'a>) -> Result<L<'a>> {
    call(
        root(p)?.get(c"providerBinding")?,
        c"toLegacyProviderView",
        &[v],
    )
}
#[derive(Clone, Copy)]
enum Query {
    Spawn,
    Model,
    Summary,
}
fn evaluate<'a>(p: L<'a>, op: Query, a: L<'a>, b: L<'a>, cpr: bool) -> Result<L<'a>> {
    let legacy = p.get(c"legacy")?;
    let router = p.get(c"router")?;
    match op {
        Query::Spawn => {
            if cpr {
                call(router, c"resolveSpawnEnv", &[router_input(p, a)?])
            } else {
                method(p, legacy, c"resolveSpawnEnv", "legacy")?.call_plain(&[view(p, a)?])
            }
        }
        Query::Model => {
            if cpr {
                call(router, c"resolveSessionWireModel", &[a, b])
            } else {
                method(p, legacy, c"resolveSessionWireModel", "legacy")?.call_plain(&[a, b])
            }
        }
        Query::Summary => {
            let provider = if cpr {
                let store = p.get(c"store")?;
                let key = if callable(store.get(c"getProviderSummary")?)? {
                    c"getProviderSummary"
                } else {
                    c"getProvider"
                };
                call(store, key, &[a, b])?
            } else {
                method(p, legacy, c"getProviderSummary", "legacy")?.call_plain(&[a, b])?
            };
            summary::safe(p, provider, a, b)
        }
    }
}
fn query<'a>(p: L<'a>, op: Query, a: L<'a>, b: L<'a>) -> Result<L<'a>> {
    let mode = p.get(c"mode")?;
    if eq(mode, "cpr")? {
        return evaluate(p, op, a, b, true);
    }
    let legacy = evaluate(p, op, a, b, false)?;
    if eq(mode, "shadow")? {
        let (name, binding) = match op {
            Query::Spawn => ("resolveSpawn", a),
            Query::Model => ("resolveWireModel", null(p)?),
            Query::Summary => ("providerSummary", null(p)?),
        };
        let evaluated = (|| {
            report(
                p,
                name,
                binding,
                legacy,
                evaluate(p, op, a, b, true)?,
                null(p)?,
            )
        })();
        if let Err(e) = evaluated {
            let error = caught_value(p, e)?;
            report(p, name, binding, legacy, null(p)?, error)?;
        }
    }
    Ok(legacy)
}
fn report<'a>(
    p: L<'a>,
    name: &str,
    binding: L<'a>,
    old: L<'a>,
    new: L<'a>,
    error: L<'a>,
) -> Result<()> {
    let listener = p.get(c"onDiff")?;
    let logger = p.get(c"logger")?;
    if !listener.truthy()? && !logger.truthy()? {
        return Ok(());
    }
    let found = set(p)?;
    diagnostics::secrets(old, found)?;
    diagnostics::secrets(new, found)?;
    let old = diagnostics::redact(p, old, found)?;
    let new = diagnostics::redact(p, new, found)?;
    let diffs = array(p)?;
    let error = if error.truthy()? {
        let code = string(or(error.get(c"code")?, text(p, "")?)?)?;
        freeze(fields(
            p,
            &[
                ("message", text(p, "CPR shadow evaluation failed")?),
                (
                    "code",
                    if matches(code, "^[A-Z][A-Z0-9_]{0,63}$")? {
                        code
                    } else {
                        null(p)?
                    },
                ),
            ],
        )?)?
    } else {
        diagnostics::diff(p, old, new, text(p, "$")?, diffs)?;
        for i in 0..length(diffs)? {
            freeze(diffs.element(i)?)?;
        }
        null(p)?
    };
    let identity = if binding.truthy()? {
        freeze(pick(
            binding,
            &[
                c"sessionId",
                c"cli",
                c"providerId",
                c"roleKind",
                c"agentRole",
                c"routeName",
            ],
        )?)?
    } else {
        null(p)?
    };
    let report = freeze(fields(
        p,
        &[
            ("operation", text(p, name)?),
            ("binding", identity),
            ("equal", flag(p, !error.truthy()? && length(diffs)? == 0)?),
            ("differences", freeze(diffs)?),
            ("error", error),
        ],
    )?)?;
    if listener.truthy()? {
        p.catch(|| listener.call_plain(&[report]))?;
    }
    if logger.truthy()? {
        p.catch(|| {
            call(
                logger,
                c"debug",
                &[text(p, "ProviderRouterPort shadow comparison")?, report],
            )
        })?;
    }
    Ok(())
}
fn child<'a>(p: L<'a>, base: L<'a>, binding: L<'a>, extra: L<'a>) -> Result<L<'a>> {
    let binding = assert_binding(p, binding)?;
    if !object(base)? || base.is_array()? {
        return contract::fail(
            p,
            "base environment must be an object",
            "PROVIDER_ENV_INVALID",
        );
    }
    if eq(p.get(c"mode")?, "cpr")? {
        call(
            p.get(c"router")?,
            c"buildChildEnv",
            &[base, router_input(p, binding)?, extra],
        )
    } else {
        method(p, p.get(c"legacy")?, c"buildChildEnv", "legacy")?.call_plain(&[
            base,
            view(p, binding)?,
            extra,
        ])
    }
}
pub(super) fn usage<'a>(p: L<'a>, input: L<'a>, binding: L<'a>) -> Result<L<'a>> {
    let binding = if binding.nullish()? {
        null(p)?
    } else {
        assert_binding(p, binding)?
    };
    let router = p.get(c"router")?;
    let legacy = p.get(c"legacy")?;
    let options = fields(p, &[("generateId", flag(p, false)?)])?;
    let normalized = if eq(p.get(c"mode")?, "cpr")? {
        call(router, c"normalizeUsageEvent", &[input, options])?
    } else if callable(legacy.optional(c"normalizeUsageEvent")?)? {
        call(legacy, c"normalizeUsageEvent", &[input, options])?
    } else {
        input
    };
    let data = spread(normalized)?;
    let outcome = input.get(c"proxyOutcome")?;
    if outcome.truthy()? {
        data.set(c"proxyOutcome", outcome)?;
    }
    call(
        root(p)?.get(c"usageObserved")?,
        c"createUsageObserved",
        &[data, binding],
    )
}

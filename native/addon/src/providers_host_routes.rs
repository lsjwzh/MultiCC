//! Internal provider host route. Rust owns dispatch, projections, sequencing and
//! failure boundaries; live ports preserve the session/SDK objects' identities.
use crate::host_api::*;
use napi_derive::napi;
use std::ffi::CStr;
mod catalog;
mod mutations;
const HOST_PATH: &str = "/api/__host/providers";
fn deps(s: L<'_>) -> Result<L<'_>> {
    s.get(c"deps")
}
fn ports(s: L<'_>) -> Result<L<'_>> {
    s.get(c"ports")
}
fn binding(s: L<'_>) -> Result<L<'_>> {
    ports(s)?.get(c"binding")
}
fn body(s: L<'_>) -> Result<L<'_>> {
    s.get(c"body")
}
fn providers(s: L<'_>) -> Result<L<'_>> {
    deps(s)?.get(c"providers")
}
fn txt(v: L<'_>) -> Result<L<'_>> {
    if v.kind()? == sys::ValueType::napi_string {
        Ok(v)
    } else {
        text(v, "")
    }
}
fn param<'a>(s: L<'a>, k: &CStr) -> Result<L<'a>> {
    txt(body(s)?.get(k)?)
}
fn input(v: L<'_>) -> Result<L<'_>> {
    if v.truthy()? && object(v)? && !v.is_array()? {
        Ok(v)
    } else {
        fields(v, &[])
    }
}
fn ok<'a>(s: L<'a>, pairs: &[(&str, L<'a>)]) -> Result<L<'a>> {
    let out = fields(s, &[("ok", flag(s, true)?)])?;
    out.spread_from(fields(s, pairs)?)?;
    Ok(out)
}
fn failure<'a>(s: L<'a>, message: L<'a>) -> Result<L<'a>> {
    fields(
        s,
        &[
            ("ok", flag(s, false)?),
            ("error", fields(s, &[("message", message)])?),
        ],
    )
}
fn public_error<'a>(p: L<'a>, e: L<'a>, fallback: L<'a>) -> Result<L<'a>> {
    call(
        p.get(c"safety")?,
        c"sanitizePublicText",
        &[if e.truthy()? { e.get(c"message")? } else { e }, fallback],
    )
}
fn public_text<'a>(p: L<'a>, v: L<'a>, fallback: L<'a>) -> Result<L<'a>> {
    call(
        p.get(c"safety")?,
        c"sanitizePublicText",
        &[txt(v)?, fallback],
    )
}
fn import_error<'a>(p: L<'a>, e: L<'a>) -> Result<L<'a>> {
    let out = fields(
        p,
        &[(
            "error",
            public_error(p, e, text(p, "provider import failed")?)?,
        )],
    )?;
    if e.truthy()? && e.get(c"code")?.truthy()? {
        out.set(
            c"code",
            call(
                p.get(c"safety")?,
                c"safeCode",
                &[string(e.get(c"code")?)?, text(p, "PROVIDER_IMPORT_FAILED")?],
            )?,
        )?;
    }
    if e.truthy()? && e.get(c"reason")?.truthy()? {
        out.set(
            c"reason",
            public_text(p, e.get(c"reason")?, text(p, "provider import failed")?)?,
        )?;
    }
    Ok(out)
}
// A synchronous try boundary does not accidentally adopt a Promise returned by
// a synchronous store method. Async operations explicitly use guarded_async.
fn guarded<'a>(s: L<'a>, fallback: &str, run: impl FnOnce() -> Result<L<'a>>) -> Result<L<'a>> {
    match run() {
        Ok(v) => Ok(v),
        Err(e) => {
            let cause = s.exception_value()?.unwrap_or(error_value(s, &e.reason)?);
            failure(s, public_error(ports(s)?, cause, text(s, fallback)?)?)
        }
    }
}
fn guarded_async<'a>(
    s: L<'a>,
    fallback: &str,
    run: impl FnOnce() -> Result<L<'a>>,
) -> Result<L<'a>> {
    s.set(c"fallback", text(s, fallback)?)?;
    recover(async_result(s, run)?, s, |s, a| {
        failure(s, public_error(ports(s)?, a[0], s.get(c"fallback")?)?)
    })
}
fn summary<'a>(s: L<'a>, app: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let v = call(
        deps(s)?.get(c"providerRouterRuntime")?,
        c"getProviderSummary",
        &[app, id],
    )?;
    if v.truthy()? {
        Ok(v)
    } else {
        fields(s, &[])
    }
}
fn filtered(v: L<'_>) -> Result<L<'_>> {
    if v.is_string("claude")? || v.is_string("codex")? {
        Ok(v)
    } else {
        undef(v)
    }
}
fn lookup(s: L<'_>) -> Result<L<'_>> {
    call(
        providers(s)?,
        c"getProvider",
        &[param(s, c"appType")?, param(s, c"id")?],
    )
}
fn target(s: L<'_>) -> Result<L<'_>> {
    let v = body(s)?.get(c"targetProviderId")?;
    if v.nullish()? || v.is_string("")? {
        null(s)
    } else {
        call(string(v)?, c"trim", &[])
    }
}
fn refs(s: L<'_>) -> Result<L<'_>> {
    refs_for(s, param(s, c"appType")?, param(s, c"id")?)
}
fn refs_for<'a>(s: L<'a>, app: L<'a>, id: L<'a>) -> Result<L<'a>> {
    call(
        deps(s)?,
        c"findProviderReferences",
        &[fields(
            s,
            &[
                ("appType", app),
                ("providerId", id),
                ("sessions", deps(s)?.get(c"persistedSessions")?),
                ("defaults", deps(s)?.get(c"providerDefaults")?),
                ("aux", call(deps(s)?, c"getAuxConfig", &[])?),
            ],
        )?],
    )
}
fn handle(s: L<'_>) -> Result<L<'_>> {
    let op = body(s)?.get(c"op")?;
    if op.is_string("catalog")? {
        return catalog::start(s);
    }
    if op.is_string("catalogRefresh")? {
        let rt = deps(s)?.get(c"codexAccountModelCatalogRuntime")?;
        let ids = body(s)?.get(c"providerIds")?;
        if rt.truthy()? && ids.is_array()? {
            ids.for_each(|id| {
                if id.kind()? == sys::ValueType::napi_string {
                    ignored(s, || call(rt, c"refreshProvider", &[id]))?;
                }
                Ok(())
            })?;
        }
        return ok(s, &[]);
    }
    if op.is_string("usageStats")? {
        return guarded(s, "provider stats failed", || {
            ok(
                s,
                &[("stats", call(providers(s)?, c"getProviderUsageStats", &[])?)],
            )
        });
    }
    if op.is_string("import")? {
        return match call(providers(s)?, c"importFromCcSwitch", &[])
            .and_then(|v| ok(s, &[("result", v)]))
        {
            Ok(v) => Ok(v),
            Err(e) => {
                let cause = s.exception_value()?.unwrap_or(error_value(s, &e.reason)?);
                let dto = import_error(ports(s)?, cause)?;
                let err = fields(s, &[("message", dto.get(c"error")?)])?;
                for k in [c"code", c"reason"] {
                    let v = dto.get(k)?;
                    if !v.undefined()? {
                        err.set(k, v)?;
                    }
                }
                fields(s, &[("ok", flag(s, false)?), ("error", err)])
            }
        };
    }
    if op.is_string("create")? || op.is_string("update")? {
        let v = input(body(s)?.get(c"body")?)?;
        return if op.is_string("create")? {
            guarded(s, "provider create failed", || {
                ok(
                    s,
                    &[("result", call(providers(s)?, c"createProvider", &[v])?)],
                )
            })
        } else {
            guarded(s, "provider update failed", || {
                call(
                    providers(s)?,
                    c"updateProvider",
                    &[param(s, c"appType")?, param(s, c"id")?, v],
                )?;
                ok(s, &[])
            })
        };
    }
    if op.is_string("deleteFacts")? {
        let r = refs(s)?;
        return ok(
            s,
            &[
                ("references", r),
                (
                    "forceable",
                    flag(
                        s,
                        callable(deps(s)?.get(c"applySessionPatch")?)?
                            && callable(deps(s)?.get(c"clearAuxProvider")?)?,
                    )?,
                ),
            ],
        );
    }
    if op.is_string("deleteExec")? {
        return mutations::delete(s);
    }
    if op.is_string("probeFacts")? {
        return ok(s, &[("exists", flag(s, lookup(s)?.truthy()?)?)]);
    }
    if op.is_string("probeExec")? {
        return guarded_async(s, "provider probe failed", || {
            if !lookup(s)?.truthy()? {
                return failure(s, text(s, "provider not found")?);
            }
            let env = call(
                providers(s)?,
                c"claudeProbeRouteEnv",
                &[
                    param(s, c"appType")?,
                    param(s, c"id")?,
                    call(deps(s)?, c"getPort", &[])?,
                ],
            )?;
            if env.truthy()? {
                then(
                    call(
                        providers(s)?,
                        c"probeRelayModels",
                        &[
                            env,
                            body(s)?.get(c"candidates")?,
                            deps(s)?.get(c"claudeCmd")?,
                        ],
                    )?,
                    s,
                    probe_result,
                )
            } else {
                probe_result(
                    s,
                    &mut [fields(
                        s,
                        &[
                            ("tested", array(s)?),
                            ("accepted", array(s)?),
                            ("error", text(s, "no base url")?),
                        ],
                    )?],
                )
            }
        });
    }
    if op.is_string("reassignFacts")? {
        return ok(
            s,
            &[
                ("sourceExists", flag(s, lookup(s)?.truthy()?)?),
                (
                    "patchRuntime",
                    flag(s, callable(deps(s)?.get(c"applySessionPatch")?)?)?,
                ),
            ],
        );
    }
    if op.is_string("reassignTarget")? {
        let id = target(s)?;
        let v = if id.truthy()? {
            call(providers(s)?, c"getProvider", &[undef(s)?, id])?
        } else {
            null(s)?
        };
        return ok(s, &[("target", fallback(v, V::Null)?)]);
    }
    if op.is_string("reassignExec")? {
        return mutations::reassign(s);
    }
    if op.is_string("relayShareFacts")? || op.is_string("relayImportFacts")? {
        let p = lookup(s)?;
        let out = ok(
            s,
            &[
                (
                    "provider",
                    if p.truthy()? {
                        pick(p, &[c"name"])?
                    } else {
                        null(s)?
                    },
                ),
                (
                    "summary",
                    summary(s, param(s, c"appType")?, param(s, c"id")?)?,
                ),
            ],
        )?;
        if op.is_string("relayImportFacts")? {
            out.set(
                c"token",
                if callable(providers(s)?.get(c"getRelayImportToken")?)? {
                    call(
                        providers(s)?,
                        c"getRelayImportToken",
                        &[param(s, c"appType")?, param(s, c"id")?],
                    )?
                } else {
                    text(s, "")?
                },
            )?;
        }
        return Ok(out);
    }
    if op.is_string("relayModelsSync")? {
        let found = lookup(s)?.truthy()?;
        let rt = deps(s)?.get(c"relayModelCatalogRuntime")?;
        let available = rt.truthy()? && callable(rt.get(c"syncProvider")?)?;
        s.set(c"found", flag(s, found)?)?;
        s.set(c"available", flag(s, available)?)?;
        if found && available {
            return then(
                call(
                    rt,
                    c"syncProvider",
                    &[
                        param(s, c"appType")?,
                        param(s, c"id")?,
                        fields(s, &[("force", flag(s, true)?)])?,
                    ],
                )?,
                s,
                |s, a| {
                    ok(
                        s,
                        &[
                            ("found", s.get(c"found")?),
                            ("available", s.get(c"available")?),
                            ("result", a[0]),
                        ],
                    )
                },
            );
        }
        return ok(
            s,
            &[
                ("found", flag(s, found)?),
                ("available", flag(s, available)?),
                ("result", null(s)?),
            ],
        );
    }
    if op.is_string("relayShareCreate")? {
        return mutations::share_create(s);
    }
    if op.is_string("relaySharesList")? {
        return guarded_async(s, "relay share list failed", || {
            then(
                call(
                    deps(s)?.get(c"providerRelayShares")?,
                    c"list",
                    &[pick(body(s)?, &[c"appType", c"providerId"])?],
                )?,
                s,
                |s, a| ok(s, &[("shares", a[0])]),
            )
        });
    }
    if op.is_string("relayShareRevoke")? {
        return guarded_async(s, "relay share revoke failed", || {
            then(
                call(
                    deps(s)?.get(c"providerRelayShares")?,
                    c"revoke",
                    &[param(s, c"id")?],
                )?,
                s,
                |s, a| ok(s, &[("share", a[0])]),
            )
        });
    }
    if op.is_string("relayShareCodeFacts")? {
        return guarded_async(s, "relay share copy failed", || {
            then(
                call(
                    deps(s)?.get(c"providerRelayShares")?,
                    c"getCredential",
                    &[param(s, c"id")?],
                )?,
                s,
                |s, a| {
                    let found = a[0];
                    if !found.truthy()? || !found.get(c"ok")?.truthy()? {
                        return ok(s, &[("found", found)]);
                    }
                    let share = found.get(c"share")?;
                    let app = share.get(c"appType")?;
                    let id = share.get(c"providerId")?;
                    let p = call(providers(s)?, c"getProvider", &[app, id])?;
                    ok(
                        s,
                        &[
                            ("found", found),
                            (
                                "provider",
                                if p.truthy()? {
                                    pick(p, &[c"name"])?
                                } else {
                                    null(s)?
                                },
                            ),
                            ("summary", summary(s, app, id)?),
                        ],
                    )
                },
            )
        });
    }
    if op.is_string("speedtestFacts")? {
        return guarded(s, "provider speedtest failed", || catalog::speedtest(s));
    }
    if op.is_string("v1Providers")? {
        return guarded(s, "provider list failed", || {
            ok(
                s,
                &[(
                    "providers",
                    call(
                        providers(s)?,
                        c"listProviders",
                        &[filtered(param(s, c"appType")?)?],
                    )?,
                )],
            )
        });
    }
    if op.is_string("defaultsGet")? {
        return ok(
            s,
            &[(
                "defaults",
                call(deps(s)?.get(c"defaultsOwner")?, c"snapshot", &[])?,
            )],
        );
    }
    if op.is_string("normalizeId")? {
        let f = providers(s)?.get(c"normalizeOfficialProviderId")?;
        return ok(
            s,
            &[(
                "id",
                if callable(f)? {
                    f.call_plain(&[param(s, c"cli")?, body(s)?.get(c"id")?])?
                } else {
                    body(s)?.get(c"id")?
                },
            )],
        );
    }
    if op.is_string("providerSummary")? {
        let app = param(s, c"appType")?;
        let v = call(
            deps(s)?.get(c"providerRouterRuntime")?,
            c"getProviderSummary",
            &[
                if app.truthy()? { app } else { undef(s)? },
                param(s, c"id")?,
            ],
        )?;
        let out = if v.truthy()? {
            fields(
                s,
                &[
                    ("appType", v.get(c"appType")?),
                    ("virtual", flag(s, v.get(c"virtual")?.truthy()?)?),
                    ("apiFormat", v.get(c"apiFormat")?),
                    ("protocol", v.get(c"protocol")?),
                    ("baseUrl", flag(s, v.get(c"baseUrl")?.truthy()?)?),
                    ("hasToken", flag(s, v.get(c"hasToken")?.truthy()?)?),
                ],
            )?
        } else {
            null(s)?
        };
        return ok(s, &[("summary", out)]);
    }
    if op.is_string("defaultsPersist")? {
        call(
            deps(s)?.get(c"defaultsOwner")?,
            c"patch",
            &[body(s)?.get(c"next")?],
        )?;
        call(deps(s)?, c"saveProviderDefaults", &[])?;
        return ok(
            s,
            &[(
                "defaults",
                call(deps(s)?.get(c"defaultsOwner")?, c"snapshot", &[])?,
            )],
        );
    }
    null(s)
}
fn probe_result<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let safe = call(
        ports(s)?.get(c"native")?,
        c"providerSanitizeProbeResult",
        &[a[0]],
    )?;
    if body(s)?.get(c"resultEncoding")?.is_string("json")? {
        ok(s, &[("resultJson", json_call(s, c"stringify", safe)?)])
    } else {
        ok(s, &[("result", safe)])
    }
}
fn validate(d: L<'_>) -> Result<()> {
    let required = |v: L<'_>, message: &str| -> Result<()> {
        if !callable(v)? {
            Err(d.type_error(message))
        } else {
            Ok(())
        }
    };
    if !d.truthy()? || !object(d)? {
        return Err(d.type_error("[providers-host] dependencies are required"));
    }
    for k in [
        c"findProviderReferences",
        c"getAuxConfig",
        c"getPort",
        c"saveProviderDefaults",
        c"validProviderId",
    ] {
        required(
            d.get(k)?,
            &format!(
                "[providers-host] dependency missing: {}",
                k.to_str().unwrap()
            ),
        )?;
    }
    let p = d.get(c"providers")?;
    if !p.truthy()? || !object(p)? {
        return Err(d.type_error("[providers-host] providers is required"));
    }
    for k in [
        c"getCcSwitchStatus",
        c"listProviders",
        c"getProviderUsageStats",
        c"importFromCcSwitch",
        c"createProvider",
        c"updateProvider",
        c"deleteProvider",
        c"getProvider",
        c"probeRelayModels",
        c"claudeProbeRouteEnv",
    ] {
        required(
            p.get(k)?,
            &format!(
                "[providers-host] providers.{} is required",
                k.to_str().unwrap()
            ),
        )?;
    }
    required(
        d.get(c"providerRouterRuntime")?
            .optional(c"getProviderSummary")?,
        "[providers-host] providerRouterRuntime.getProviderSummary is required",
    )?;
    let defaults = d.get(c"providerDefaults")?;
    if !defaults.truthy()? || !object(defaults)? {
        return Err(d.type_error("[providers-host] providerDefaults object is required"));
    }
    let owner = d.get(c"defaultsOwner")?;
    for k in [c"snapshot", c"patch"] {
        required(
            owner.optional(k)?,
            "[providers-host] defaultsOwner is required",
        )?;
    }
    let shares = d.get(c"providerRelayShares")?;
    for k in [
        c"create",
        c"list",
        c"getCredential",
        c"revoke",
        c"revokeProvider",
    ] {
        required(
            shares.optional(k)?,
            "[providers-host] providerRelayShares runtime is required",
        )?;
    }
    if d.get(c"claudeCmd")?.kind()? != sys::ValueType::napi_string {
        return Err(d.type_error("[providers-host] claudeCmd is required"));
    }
    Ok(())
}
#[napi]
pub fn providers_host_routes_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let api = methods(
        p,
        &[
            ("publicError", 2, |p, a| public_error(p, a[0], a[1])),
            ("publicText", 2, |p, a| public_text(p, a[0], a[1])),
            ("importErrorDto", 1, |p, a| import_error(p, a[0])),
            ("sanitizeProbeResult", 1, |p, a| {
                call(p.get(c"native")?, c"providerSanitizeProbeResult", &[a[0]])
            }),
        ],
    )?;
    api.set(c"HOST_PATH", text(p, HOST_PATH)?)?;
    api.set(
        c"mountProvidersHostRoute",
        function(p, "mountProvidersHostRoute", 1, 2, |p, a| {
            if !a[0].truthy()? || !callable(a[0].optional(c"post")?)? {
                return Err(p.type_error("[providers-host] Express-compatible app is required"));
            }
            let d = default_object(a[1])?;
            validate(d)?;
            let local = d.get(c"isLocal")?;
            let clock = d.get(c"now")?;
            let logger = d.get(c"logger")?;
            let owner = fields(
                p,
                &[
                    ("ports", p),
                    ("deps", d),
                    (
                        "isLocal",
                        if local.truthy()? {
                            local
                        } else {
                            p.get(c"binding")?
                                .get(c"requestLocality")?
                                .get(c"isLocalRequest")?
                        },
                    ),
                    (
                        "now",
                        if callable(clock)? {
                            clock
                        } else {
                            p.global()?.get(c"Date")?.get(c"now")?
                        },
                    ),
                    (
                        "logger",
                        if logger.truthy()? {
                            logger
                        } else {
                            p.global()?.get(c"console")?
                        },
                    ),
                ],
            )?;
            let handler = function(owner, "providersHostHandler", 2, 2, |o, a| {
                if !o.get(c"isLocal")?.call_plain(&[a[0]])?.truthy()? {
                    return error(a[1], 404, "not found", false);
                }
                let s = fields(o, &[])?;
                s.spread_from(o)?;
                s.set(c"body", input(a[0].get(c"body")?)?)?;
                s.set(c"res", a[1])?;
                // Use then(success, failure), not catch: response serialization errors
                // belong to the caller, not the operation failure boundary.
                call(
                    async_result(s, || handle(s))?,
                    c"then",
                    &[
                        function(s, "fulfilled", 1, 1, |s, a| {
                            if a[0].equals(null(s)?)? {
                                error(s.get(c"res")?, 400, "unknown host operation", false)
                            } else {
                                send(s.get(c"res")?, None, a[0])
                            }
                        })?,
                        function(s, "rejected", 1, 1, |s, _| {
                            error(s.get(c"res")?, 500, "host operation failed", false)
                        })?,
                    ],
                )
            })?;
            call(a[0], c"post", &[text(p, HOST_PATH)?, handler])?;
            undef(p)
        })?,
    )?;
    Ok(api.raw())
}

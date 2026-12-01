//! Synchronous internal subagent host protocol. Rust owns projection, dispatch,
//! failure boundaries and persist-before-mutate ordering. Live callbacks retain
//! existing session/Express identities until those owners migrate.
use crate::host_api::*;
use napi_derive::napi;
const HOST_PATH: &str = "/api/__host/subagent-defaults";
fn string_param(v: L<'_>) -> Result<L<'_>> {
    if v.kind()? == sys::ValueType::napi_string {
        Ok(v)
    } else {
        text(v, "")
    }
}
fn record(v: L<'_>) -> Result<bool> {
    Ok(v.truthy()? && object(v)? && !v.is_array()?)
}
fn or_empty(v: L<'_>) -> Result<L<'_>> {
    if v.truthy()? {
        Ok(v)
    } else {
        text(v, "")
    }
}
fn nullable(v: L<'_>) -> Result<L<'_>> {
    if v.nullish()? {
        null(v)
    } else {
        Ok(v)
    }
}
// The original projection checks for null, then reads present properties again.
fn projection_value<'a>(desired: L<'a>, key: &std::ffi::CStr) -> Result<L<'a>> {
    if desired.get(key)?.nullish()? {
        null(desired)
    } else {
        desired.get(key)
    }
}

fn plan<'a>(p: L<'a>, sessions: L<'a>) -> Result<L<'a>> {
    let list = if sessions.instance_of(p.global()?.get(c"Map")?)? {
        call(
            p.global()?.get(c"Array")?,
            c"from",
            &[call(sessions, c"values", &[])?],
        )?
    } else if sessions.is_array()? {
        sessions
    } else {
        array(p)?
    };
    let out = array(p)?;
    list.for_each(|s| {
        if !s.truthy()? || !object(s)? {
            return Ok(());
        }
        let desired = p
            .catch(|| {
                call(
                    p.get(c"native")?,
                    c"sessionPendingDesiredSession",
                    &[s, p.get(c"assign")?],
                )
            })?
            .unwrap_or(s);
        let id = string(or_empty(s.get(c"id")?)?)?;
        let mut name = s.get(c"label")?;
        if !name.truthy()? {
            name = s.get(c"name")?;
        }
        if !name.truthy()? {
            name = s.get(c"id")?;
        }
        let row = fields(
            p,
            &[
                ("id", id),
                ("name", string(or_empty(name)?)?),
                ("cli", or_empty(desired.get(c"cli")?)?),
                ("kind", or_empty(desired.get(c"kind")?)?),
                ("type", projection_value(desired, c"type")?),
                (
                    "ephemeral",
                    flag(p, desired.get(c"ephemeral")?.equals(flag(p, true)?)?)?,
                ),
                ("loginFlow", projection_value(desired, c"loginFlow")?),
                ("provider", projection_value(desired, c"provider")?),
                ("subagent", projection_value(desired, c"subagent")?),
                (
                    "pending",
                    flag(p, s.get(c"pendingConfiguration")?.truthy()?)?,
                ),
            ],
        )?;
        call(out, c"push", &[row])?;
        Ok(())
    })?;
    Ok(out)
}
fn facts<'a>(p: L<'a>, d: L<'a>, b: L<'a>) -> Result<L<'a>> {
    let family = string_param(b.get(c"family")?)?;
    let id = string_param(b.get(c"providerId")?)?;
    let valid = p
        .catch(|| {
            d.get(c"validProviderId")?
                .call_plain(&[family, id])?
                .optional(c"ok")?
                .equals(flag(p, true)?)
        })?
        .unwrap_or(false);
    let providers = d.get(c"providers")?;
    let mut proxyable = false;
    let mut official = false;
    if family.is_string("codex")? {
        proxyable = p
            .catch(|| {
                let f = providers.get(c"codexProviderProxyable")?;
                if f.nullish()? {
                    Ok(false)
                } else {
                    f.call(providers, &[id])?.truthy()
                }
            })?
            .unwrap_or(false);
        let provider = p
            .catch(|| {
                if callable(providers.get(c"getProvider")?)? {
                    call(providers, c"getProvider", &[text(p, "codex")?, id])
                } else {
                    null(p)
                }
            })?
            .unwrap_or(null(p)?);
        if provider.truthy()? {
            if callable(providers.get(c"isOfficialCodexOAuthProvider")?)? {
                official = p
                    .catch(|| {
                        call(providers, c"isOfficialCodexOAuthProvider", &[provider])?.truthy()
                    })?
                    .unwrap_or(false);
            } else {
                official = provider.get(c"isOfficial")?.equals(flag(p, true)?)?;
            }
        }
    }
    fields(
        p,
        &[
            ("valid", flag(p, valid)?),
            ("proxyable", flag(p, proxyable)?),
            ("official", flag(p, official)?),
        ],
    )
}
fn patch<'a>(p: L<'a>, d: L<'a>, b: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let target = b.get(c"subagent")?;
    let body = fields(
        p,
        &[("subagent", if record(target)? { target } else { null(p)? })],
    )?;
    if record(target)? {
        body.set(c"subagentInherited", flag(p, true)?)?;
    }
    let dry = b.get(c"dryRun")?.equals(flag(p, true)?)?;
    if dry && !callable(d.get(c"previewSessionPatch")?)? {
        return fields(p, &[("ok", flag(p, true)?), ("compat", flag(p, true)?)]);
    }
    // Deliberately do not await: the retired API's callbacks are synchronous.
    let result = match d
        .get(if dry {
            c"previewSessionPatch"
        } else {
            c"applySessionPatch"
        })?
        .call_plain(&[id, body])
    {
        Ok(v) => v,
        Err(e) => {
            let cause = p.exception_value()?.unwrap_or(error_value(p, &e.reason)?);
            fields(
                p,
                &[
                    ("status", num(p, 500.0)?),
                    (
                        "body",
                        fields(
                            p,
                            &[(
                                "error",
                                if cause.truthy()? {
                                    cause.get(c"message")?
                                } else {
                                    cause
                                },
                            )],
                        )?,
                    ),
                ],
            )?
        }
    };
    let status = if result.truthy()? {
        result.get(c"status")?
    } else {
        result
    };
    if !result.truthy()? || !status.equals(num(p, 200.0)?)? {
        let body = if result.truthy()? {
            result.get(c"body")?
        } else {
            result
        };
        let detail = if body.truthy()? {
            body.get(c"error")?
        } else {
            body
        };
        return fields(
            p,
            &[
                ("ok", flag(p, true)?),
                (
                    "status",
                    if result.truthy()? && status.kind()? == sys::ValueType::napi_number {
                        status
                    } else {
                        num(p, 500.0)?
                    },
                ),
                (
                    "detail",
                    p.get(c"sanitize")?
                        .call_plain(&[detail, text(p, "session patch rejected")?])?,
                ),
            ],
        );
    }
    let body = result.get(c"body")?;
    fields(
        p,
        &[
            ("ok", flag(p, true)?),
            ("status", num(p, 200.0)?),
            (
                "deferred",
                flag(
                    p,
                    body.truthy()? && body.get(c"deferred")?.equals(flag(p, true)?)?,
                )?,
            ),
        ],
    )
}
fn handle<'a>(o: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let p = o.get(c"ports")?;
    let d = o.get(c"deps")?;
    let local = o.get(c"isLocal")?;
    if !local.call_plain(&[a[0]])?.truthy()? {
        return error(a[1], 404, "not found", false);
    }
    let input = a[0].get(c"body")?;
    let b = if record(input)? {
        input
    } else {
        fields(p, &[])?
    };
    let op = b.get(c"op")?;
    let defaults = d.get(c"providerDefaults")?;
    let result = if op.is_string("state")? {
        let own = call(
            p.global()?
                .get(c"Object")?
                .get(c"prototype")?
                .get(c"hasOwnProperty")?,
            c"call",
            &[defaults, text(p, "subagent")?],
        )?
        .truthy()?;
        fields(
            p,
            &[
                (
                    "subagent",
                    if own {
                        defaults.get(c"subagent")?
                    } else {
                        null(p)?
                    },
                ),
                ("sessions", plan(p, d.get(c"sessions")?)?),
            ],
        )?
    } else if op.is_string("facts")? {
        facts(p, d, b)?
    } else if op.is_string("persist")? {
        let next = fields(p, &[])?;
        next.spread_from(defaults)?;
        next.set(c"subagent", nullable(b.get(c"defaults")?)?)?;
        let ok = p
            .catch(|| d.get(c"persistDefaults")?.call_plain(&[next]))?
            .is_some();
        if ok {
            call(p.global()?.get(c"Object")?, c"assign", &[defaults, next])?;
        }
        fields(p, &[("ok", flag(p, ok)?)])?
    } else if op.is_string("patch")? {
        let id = string_param(b.get(c"sessionId")?)?;
        if !id.truthy()? {
            return error(a[1], 400, "sessionId is required", false);
        }
        patch(p, d, b, id)?
    } else {
        return error(a[1], 400, "unknown host operation", false);
    };
    send(a[1], None, result)
}
#[napi]
pub fn subagent_defaults_host_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let api = methods(p, &[("planSessions", 1, |p, a| plan(p, a[0]))])?;
    api.set(c"HOST_PATH", text(p, HOST_PATH)?)?;
    api.set(
        c"mountSubagentDefaultsHostRoute",
        function(p, "mountSubagentDefaultsHostRoute", 1, 2, |p, a| {
            if !a[0].truthy()? || !callable(a[0].get(c"post")?)? {
                return Err(
                    p.type_error("[subagent-defaults-host] Express-compatible app is required")
                );
            }
            let options = default_object(a[1])?;
            let defaults = options.get(c"providerDefaults")?;
            if !defaults.truthy()? || !object(defaults)? {
                return Err(
                    p.type_error("[subagent-defaults-host] providerDefaults object is required")
                );
            }
            let sessions = options.get(c"sessions")?;
            let valid = options.get(c"validProviderId")?;
            let providers = options.get(c"providers")?;
            let persist = options.get(c"persistDefaults")?;
            if !callable(valid)? || !callable(persist)? {
                return Err(p.type_error(
                    "[subagent-defaults-host] validProviderId and persistDefaults are required",
                ));
            }
            let d = fields(
                p,
                &[
                    ("providerDefaults", defaults),
                    ("sessions", sessions),
                    ("validProviderId", valid),
                    (
                        "providers",
                        if providers.truthy()? {
                            providers
                        } else {
                            fields(p, &[])?
                        },
                    ),
                    ("persistDefaults", persist),
                    ("applySessionPatch", options.get(c"applySessionPatch")?),
                    ("previewSessionPatch", options.get(c"previewSessionPatch")?),
                ],
            )?;
            let local = options.get(c"isLocal")?;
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
                            p.get(c"isLocal")?
                        },
                    ),
                ],
            )?;
            call(
                a[0],
                c"post",
                &[
                    text(p, HOST_PATH)?,
                    function(owner, "subagentDefaultsHostHandler", 2, 2, handle)?,
                ],
            )?;
            undef(p)
        })?,
    )?;
    Ok(api.raw())
}

use super::*;
pub(super) fn start(p: L<'_>) -> Result<L<'_>> {
    p.set(c"credentialAccountId", undef(p)?)?;
    let provider = lookup(p, route(p)?.get(c"providerId")?)?;
    if asynchronous(p)? {
        then(provider, p, found)
    } else {
        found(p, &mut [provider])
    }
}
fn asynchronous(p: L<'_>) -> Result<bool> {
    opt(p)?.get(c"getProviderAsync")?.truthy()
}
fn lookup<'a>(p: L<'a>, id: L<'a>) -> Result<L<'a>> {
    call(
        opt(p)?,
        if asynchronous(p)? {
            c"getProviderAsync"
        } else {
            c"getProvider"
        },
        &[p.get(c"protocol")?, id],
    )
}
fn found<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let r = route(p)?;
    let main = r.get(c"mainProviderId")?;
    if !a[0].truthy()?
        && claude(p)?
        && eq(r.get(c"role")?, "sub")?
        && !r.get(c"providerId")?.equals(main)?
    {
        let value = lookup(p, main)?;
        if asynchronous(p)? {
            return then(value, p, fallback);
        }
        return fallback(p, &mut [value]);
    }
    member(p, a)
}
fn fallback<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    if a[0].truthy()? {
        let r = route(p)?;
        let main = r.get(c"mainProviderId")?;
        let event = pick(r, &[c"sessionId", c"providerId"])?;
        for (key, value) in [
            (c"type", "provider-routing-fallback"),
            (c"status", "default-fallback"),
            (c"reason", "unknown-sub-provider"),
            (c"cli", "claude"),
        ] {
            event.set(key, text(p, value)?)?;
        }
        event.set(c"fallbackProviderId", main)?;
        safe(p, opt(p)?.get(c"onRoutingEvent")?, &[event])?;
        r.assign(c"providerId", main)?;
    }
    member(p, a)
}
fn member<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let v = if a[0].optional(c"virtual")?.truthy()? {
        a[0]
    } else {
        null(p)?
    };
    p.set(c"virtual", v)?;
    let custom = opt(p)?.get(c"virtualProviders")?;
    let runtime = if custom.truthy()? {
        custom
    } else {
        root(p)?.get(c"virtualProvider")?
    };
    p.set(c"runtime", runtime)?;
    if !v.truthy()? {
        return prepared_input(p, a);
    }
    if !p.get(c"refreshed")?.truthy()? {
        let refresh = call(
            runtime,
            if asynchronous(p)? {
                c"refreshAsync"
            } else {
                c"refresh"
            },
            &[v],
        )?;
        return then(refresh, p, |p, _| {
            p.set(c"refreshed", flag(p, true)?)?;
            resolve(p)
        });
    }
    resolve(p)
}
fn resolve(p: L<'_>) -> Result<L<'_>> {
    let value = call(
        p.get(c"runtime")?,
        if asynchronous(p)? {
            c"resolveAsync"
        } else {
            c"resolve"
        },
        &[
            p.get(c"virtual")?,
            fields(
                p,
                &[
                    ("model", route(p)?.get(c"model")?),
                    ("request", p.get(c"request")?),
                ],
            )?,
        ],
    )?;
    if asynchronous(p)? {
        then(value, p, prepared_input)
    } else {
        prepared_input(p, &mut [value])
    }
}
fn prepared_input<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let o = opt(p)?;
    let req = p.get(c"req")?;
    let provider = a[0];
    p.set(c"provider", provider)?;
    let r = route(p)?;
    let r = if p.get(c"virtual")?.truthy()? {
        copy(r, &[("providerId", provider.get(c"id")?)])?
    } else {
        r
    };
    let input = pick(
        o,
        &[
            c"officialProviderId",
            c"officialBaseUrl",
            c"oauthBeta",
            c"codexProxyPath",
            c"headersTimeoutMs",
        ],
    )?;
    for (key, v) in [
        (c"route", r),
        (c"provider", provider),
        (c"body", p.get(c"body")?),
        (c"method", req.get(c"method")?),
        (c"headers", req.get(c"headers")?),
        (
            c"officialViaProxy",
            flag(
                p,
                eq(p.get(c"env")?.get(c"CLAUDE_OFFICIAL_VIA_PROXY")?, "1")?,
            )?,
        ),
        (
            c"codexOfficialUrl",
            o.get(c"codexOfficialRelay")?.optional(c"upstreamUrl")?,
        ),
    ] {
        input.set(key, v)?
    }
    p.set(c"input", input)?;
    then(kernel(p, c"cprPrepare", input)?, p, credential)
}
fn credential<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let cred = a[0].get(c"credentialRequest")?;
    if !cred.truthy()? {
        return ready(p, a);
    }
    let o = opt(p)?;
    let provider = p.get(c"provider")?;
    let id = cred.get(c"accountId")?;
    let is_codex = eq(cred.get(c"vendor")?, "codex")?;
    p.set(c"codexCredentialRequested", flag(p, is_codex)?)?;
    let result = if is_codex {
        let official = or(o.get(c"codexOfficialRelay")?, obj(p)?)?;
        let file = if id.truthy()? {
            let resolve = official.get(c"resolveAccountAuthFile")?;
            if resolve.nullish()? {
                undef(p)?
            } else {
                resolve.call(official, &[id])?
            }
        } else {
            official.get(c"authFile")?
        };
        if official.get(c"readCredential")?.truthy()? {
            call(
                official,
                c"readCredential",
                &[fields(
                    p,
                    &[("provider", provider), ("providerId", provider.get(c"id")?)],
                )?],
            )?
        } else if id.truthy()? && !file.truthy()? {
            fields(
                p,
                &[
                    ("ok", flag(p, false)?),
                    ("reason", text(p, "account_credential_unresolved")?),
                ],
            )?
        } else {
            call(
                root(p)?.get(c"codexRelay")?,
                c"readCodexOfficialCredential",
                &[fields(p, &[("authFile", file)])?],
            )?
        }
    } else {
        p.set(c"credentialAccountId", id)?;
        let keychain = or(
            o.get(c"keychainService")?,
            text(p, "Claude Code-credentials")?,
        )?;
        let custom = o.get(c"readOfficialCredential")?;
        if custom.truthy()? {
            let arg = if id.truthy()? {
                fields(
                    p,
                    &[
                        ("provider", provider),
                        ("providerId", route(p)?.get(c"providerId")?),
                        ("accountId", id),
                        ("keychainService", keychain),
                    ],
                )?
            } else {
                keychain
            };
            custom.call_plain(&[arg])?
        } else if id.truthy()? {
            fields(
                p,
                &[
                    ("token", null(p)?),
                    ("reason", text(p, "account_credential_unresolved")?),
                ],
            )?
        } else {
            let cred = call(
                root(p)?.get(c"claudeUsage")?,
                c"readCliCredentials",
                &[fields(p, &[("keychainService", keychain)])?],
            )?;
            then(cred, p, |p, a| {
                let v = a[0];
                let expires = v.get(c"expiresAt")?;
                if v.get(c"ok")?.truthy()?
                    && (expires.nullish()? || expires.number()? > date_now(p)?.number()?)
                {
                    fields(p, &[("token", v.get(c"accessToken")?)])
                } else {
                    fields(
                        p,
                        &[
                            ("token", null(p)?),
                            (
                                "reason",
                                or(v.get(c"reason")?, text(p, "access_token_expired")?)?,
                            ),
                        ],
                    )
                }
            })?
        }
    };
    then(result, p, authenticated)
}
fn context<'a>(p: L<'a>, plan: L<'a>) -> Result<L<'a>> {
    let r = route(p)?;
    let provider = p.get(c"provider")?;
    let c = pick(r, &[c"sessionId", c"providerId", c"role", c"routeName"])?;
    let mode = plan.optional(c"mode")?;
    let src = if plan.truthy()? {
        plan.get(c"route")?
    } else {
        r
    };
    let name = if plan.truthy()? {
        plan.get(c"providerName")?
    } else {
        provider.optional(c"name")?
    };
    for (key, v) in [
        (c"providerName", or(name, r.get(c"providerId")?)?),
        (c"roleKind", r.get(c"role")?),
        (c"agentRole", or(r.get(c"agentRole")?, null(p)?)?),
        (c"model", src.get(c"model")?),
        (c"isStream", src.get(c"isStream")?),
        (
            c"protocol",
            text(
                p,
                if claude(p)? {
                    "anthropic-messages"
                } else if eq(mode, "responses-compat")? {
                    "openai-responses-compat"
                } else {
                    "openai-responses"
                },
            )?,
        ),
    ] {
        c.set(key, v)?
    }
    p.set(c"context", c)?;
    observation::activity(p, text(p, "request")?, undef(p)?)?;
    Ok(c)
}
fn authenticated<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let v = a[0];
    let codex = p.get(c"codexCredentialRequested")?.truthy()?;
    if !v.optional(if codex { c"ok" } else { c"token" })?.truthy()? {
        context(p, null(p)?)?;
        let status = num(p, if codex { 503. } else { 502. })?;
        observation::settle(
            p,
            &mut [
                text(p, "error")?,
                text(p, "OAUTH_CREDENTIAL_UNAVAILABLE")?,
                null(p)?,
                status,
                undef(p)?,
                undef(p)?,
            ],
        )?;
        let reason = v.optional(c"reason")?;
        let body = if codex {
            fields(
                p,
                &[
                    ("error", text(p, "Codex 官方账号凭据不可用，请重新登录")?),
                    ("code", text(p, "CODEX_OFFICIAL_OAUTH_UNAVAILABLE")?),
                    ("reason", or(reason, text(p, "credential_unavailable")?)?),
                ],
            )?
        } else {
            fields(
                p,
                &[(
                    "error",
                    cat(
                        p,
                        &[
                            text(p, "官方 OAuth 不可用：")?,
                            or(reason, text(p, "无法读取凭据")?)?,
                        ],
                    )?,
                )],
            )?
        };
        return fields(p, &[("status", status), ("errorBody", body)]);
    }
    let input = p.get(c"input")?;
    if codex {
        input.set(c"codexCredential", v)?
    } else {
        input.set(c"officialToken", v.get(c"token")?)?
    }
    then(kernel(p, c"cprPrepare", input)?, p, ready)
}
fn ready<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let plan = a[0].get(c"plan")?;
    let ctx = context(p, plan)?;
    fields(
        p,
        &[
            ("plan", plan),
            ("context", ctx),
            ("input", p.get(c"input")?),
            ("provider", p.get(c"provider")?),
            ("virtual", p.get(c"virtual")?),
            ("virtualRuntime", p.get(c"runtime")?),
        ],
    )
}

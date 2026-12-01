use super::*;
pub(super) fn start(s: L<'_>) -> Result<L<'_>> {
    let app = call(param(s, c"appType")?, c"trim", &[])?;
    let cli = call(param(s, c"cli")?, c"trim", &[])?;
    s.set(c"appType", app)?;
    let rt = deps(s)?.get(c"relayModelCatalogRuntime")?;
    if rt.truthy()? && callable(rt.get(c"refreshDue")?)? {
        let p = recover(
            async_result(s, || {
                call(
                    rt,
                    c"refreshDue",
                    &[fields(s, &[("appType", app), ("cli", cli)])?],
                )
            })?,
            s,
            |s, _| undef(s),
        )?;
        then(p, s, |s, _| subscriptions(s))
    } else {
        subscriptions(s)
    }
}
fn subscriptions(s: L<'_>) -> Result<L<'_>> {
    s.set(
        c"ccSwitchStatus",
        call(providers(s)?, c"getCcSwitchStatus", &[])?,
    )?;
    let subscriptions = binding(s)?.get(c"accountSubscriptionCache")?;
    s.set(c"subscriptions", subscriptions)?;
    // ready()'s synchronous throw is deliberately outside its rejection catch.
    let ready = call(subscriptions, c"ready", &[])?;
    let ignored = call(
        ready,
        c"catch",
        &[function(s, "ignore", 0, 0, |s, _| undef(s))?],
    )?;
    then(ignored, s, |s, _| limits(s))
}
fn limits(s: L<'_>) -> Result<L<'_>> {
    s.set(
        c"providers",
        call(
            providers(s)?,
            c"listProviders",
            &[filtered(s.get(c"appType")?)?],
        )?,
    )?;
    call(s.get(c"subscriptions")?, c"project", &[array(s)?])?;
    s.set(c"nowMs", s.get(c"now")?.call_plain(&[])?)?;
    let stale = deps(s)?.get(c"limitCacheStaleMs")?;
    s.set(
        c"staleAfterMs",
        if stale.truthy()? {
            stale
        } else {
            binding(s)?
                .get(c"providerLimitCache")?
                .get(c"STALE_MS_DEFAULT")?
        },
    )?;
    let cache = deps(s)?.get(c"providerLimitCache")?;
    s.set(c"cache", cache)?;
    s.set(c"limits", null(s)?)?;
    s.set(c"limitBars", fields(s, &[])?)?;
    if !cache.truthy()? {
        return virtual_start(s);
    }
    let p = async_result(s, || {
        let recorder = deps(s)?.get(c"limitRecorder")?;
        if recorder.truthy()? {
            then(
                call(cache, c"prune", &[call(recorder, c"liveKeys", &[])?])?,
                s,
                |s, _| limit_start(s),
            )
        } else {
            limit_start(s)
        }
    })?;
    then(
        recover(p, s, |s, _| {
            s.catch(|| s.get(c"iterator")?.iterator_close())?;
            undef(s)
        })?,
        s,
        |s, _| virtual_start(s),
    )
}
fn iterate(s: L<'_>) -> Result<()> {
    let (i, n) = s.get(c"providers")?.iterator()?;
    s.set(c"iterator", i)?;
    s.set(c"next", n)?;
    Ok(())
}
fn step(s: L<'_>) -> Result<Option<L<'_>>> {
    s.get(c"iterator")?.iterator_step(s.get(c"next")?)
}
fn limit_start(s: L<'_>) -> Result<L<'_>> {
    s.set(c"limits", fields(s, &[])?)?;
    iterate(s)?;
    limit_next(s)
}
fn key(p: L<'_>) -> Result<L<'_>> {
    // Provider identifiers are strings in the store contract. concat preserves
    // lone UTF-16 units in identifiers instead of roundtripping through UTF-8.
    call(
        string(p.get(c"appType")?)?,
        c"concat",
        &[text(p, ":")?, p.get(c"id")?],
    )
}
fn limit_next(s: L<'_>) -> Result<L<'_>> {
    let Some(p) = step(s)? else { return undef(s) };
    s.set(c"key", key(p)?)?;
    let pending = async_result(s, || {
        then(
            call(
                s.get(c"cache")?,
                c"get",
                &[p.get(c"appType")?, p.get(c"id")?],
            )?,
            s,
            |s, a| {
                let entry = a[0];
                let bar = if entry.truthy()? {
                    let copy = fields(s, &[])?;
                    copy.spread_from(entry)?;
                    let fetched = entry.get(c"fetchedAt")?;
                    copy.set(
                        c"stale",
                        flag(
                            s,
                            !fetched.nullish()?
                                && s.get(c"nowMs")?.number()?
                                    - entry.get(c"fetchedAt")?.number()?
                                    > s.get(c"staleAfterMs")?.number()?,
                        )?,
                    )?;
                    call(
                        ports(s)?.get(c"quota")?,
                        c"providerLimitBar",
                        &[copy, s.get(c"nowMs")?],
                    )?
                } else {
                    null(s)?
                };
                s.get(c"limits")?
                    .set_key(s.get(c"key")?, fallback(entry, V::Null)?)?;
                s.get(c"limitBars")?.set_key(s.get(c"key")?, bar)?;
                limit_next(s)
            },
        )
    })?;
    Ok(pending)
}
fn virtual_start(s: L<'_>) -> Result<L<'_>> {
    s.set(c"virtualInputs", fields(s, &[])?)?;
    iterate(s)?;
    virtual_next(s)
}
fn virtual_next(s: L<'_>) -> Result<L<'_>> {
    while let Some(p) = step(s)? {
        if !p.get(c"virtual")?.truthy()? {
            continue;
        }
        s.set(c"key", key(p)?)?;
        let result: Result<(bool, L<'_>)> = (|| {
            let v = binding(s)?.get(c"virtualProvider")?;
            let is_async = s.get(c"cache")?.optional(c"isAsync")?.truthy()?;
            let f = v.get(if is_async {
                c"snapshotAsync"
            } else {
                c"snapshot"
            })?;
            let all = call(providers(s)?, c"listProviders", &[])?;
            let value = f.call(v, &[p, all])?;
            Ok((is_async, value))
        })();
        match result {
            Ok((true, value)) => {
                let value = recover(resolved(value)?, s, |s, _| null(s))?;
                return then(value, s, |s, a| {
                    s.get(c"virtualInputs")?.set_key(s.get(c"key")?, a[0])?;
                    virtual_next(s)
                });
            }
            Ok((false, value)) => {
                s.get(c"virtualInputs")?.set_key(s.get(c"key")?, value)?;
            }
            Err(_) => {
                s.exception_value()?;
                s.get(c"virtualInputs")?.set_key(s.get(c"key")?, null(s)?)?;
            }
        }
    }
    ok(
        s,
        &[
            ("ccSwitchStatus", s.get(c"ccSwitchStatus")?),
            ("providers", s.get(c"providers")?),
            (
                "subscriptions",
                call(s.get(c"subscriptions")?, c"snapshot", &[])?,
            ),
            (
                "efforts",
                binding(s)?.get(c"cliCapability")?.get(c"EFFORTS")?,
            ),
            ("limits", s.get(c"limits")?),
            ("limitBars", s.get(c"limitBars")?),
            ("virtualInputs", s.get(c"virtualInputs")?),
            ("nowMs", s.get(c"nowMs")?),
            (
                "stats",
                call(providers(s)?, c"getProviderUsageStats", &[])?.get(c"stats")?,
            ),
            ("defaults", deps(s)?.get(c"providerDefaults")?),
            (
                "limitCacheStaleMs",
                if s.get(c"cache")?.truthy()? {
                    s.get(c"staleAfterMs")?
                } else {
                    null(s)?
                },
            ),
        ],
    )
}
pub(super) fn speedtest(s: L<'_>) -> Result<L<'_>> {
    let app = param(s, c"appType")?;
    let id = param(s, c"id")?;
    let p = lookup(s)?;
    if !p.truthy()? {
        return ok(s, &[("found", flag(s, false)?)]);
    }
    let cli = if callable(providers(s)?.get(c"resolveCliRelayTarget")?)? {
        call(providers(s)?, c"resolveCliRelayTarget", &[app, id])?
    } else {
        null(s)?
    };
    if cli.truthy()? {
        return ok(
            s,
            &[("found", flag(s, true)?), ("kind", app), ("cliRelay", cli)],
        );
    }
    let config = p.get(c"settingsConfig")?;
    let config = if config.kind()? == sys::ValueType::napi_string {
        json_call(s, c"parse", p.get(c"settingsConfig")?)?
    } else {
        let v = p.get(c"settingsConfig")?;
        if v.truthy()? {
            v
        } else {
            fields(s, &[])?
        }
    };
    let env = if config.truthy()? {
        config.get(c"env")?
    } else {
        config
    };
    let env = if env.truthy()? { env } else { fields(s, &[])? };
    let official = call(providers(s)?, c"isOfficialCodexOAuthProvider", &[p])?;
    if app.is_string("codex")? && official.truthy()? {
        return ok(
            s,
            &[
                ("found", flag(s, true)?),
                ("kind", text(s, "codex")?),
                ("official", flag(s, true)?),
                ("summary", summary(s, text(s, "codex")?, id)?),
            ],
        );
    }
    if app.is_string("codex")? {
        let target = call(providers(s)?, c"resolveCodexDirectHttp", &[id])?;
        return ok(
            s,
            &[
                ("found", flag(s, true)?),
                ("kind", text(s, "codex")?),
                ("official", flag(s, false)?),
                ("canDirect", flag(s, target.get(c"canDirect")?.truthy()?)?),
                ("reason", target.get(c"reason")?),
                ("modelOptions", target.get(c"modelOptions")?),
                ("model", target.get(c"model")?),
            ],
        );
    }
    let official = id.is_string("claude-official")?
        || call(
            binding(s)?.get(c"officialAccounts")?,
            c"officialAccountIdFromProvider",
            &[p],
        )?
        .truthy()?;
    let has_key =
        env.get(c"ANTHROPIC_API_KEY")?.truthy()? || env.get(c"ANTHROPIC_AUTH_TOKEN")?.truthy()?;
    let env = pick(
        env,
        &[
            c"ANTHROPIC_BASE_URL",
            c"ANTHROPIC_MODEL",
            c"ANTHROPIC_DEFAULT_HAIKU_MODEL",
            c"ANTHROPIC_DEFAULT_SONNET_MODEL",
        ],
    )?;
    let summary = summary(s, text(s, "claude")?, id)?;
    let models = call(
        binding(s)?
            .get(c"claudeModels")?
            .get(c"CLAUDE_MODELS_FALLBACK")?,
        c"map",
        &[function(s, "model", 1, 1, |_, a| a[0].get(c"model"))?],
    )?;
    ok(
        s,
        &[
            ("found", flag(s, true)?),
            ("kind", text(s, "claude")?),
            ("official", flag(s, official)?),
            ("hasKey", flag(s, has_key)?),
            ("env", env),
            ("summary", summary),
            ("fallbackModels", models),
            (
                "wireDefaultModel",
                providers(s)?.get(c"WIRE_DEFAULT_MODEL")?,
            ),
        ],
    )
}

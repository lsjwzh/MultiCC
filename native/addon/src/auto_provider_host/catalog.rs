use super::*;

fn model_options<'a>(f: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let options = array(f)?;
    let models = port(f, c"peekOpenCodeModels", &[])?;
    if models.truthy()? {
        models.for_each(|m| {
            if m.truthy()? && m.get(c"provider")?.equals(id)? && m.get(c"model")?.truthy()? {
                push(
                    options,
                    text(f, &format!("{}/{}", s(id)?, s(m.get(c"model")?)?))?,
                )?;
            }
            Ok(())
        })?;
    }
    Ok(options)
}
pub(super) fn lane<'a>(f: L<'a>, cli: L<'a>, ids: L<'a>) -> Result<L<'a>> {
    let host = f.get(c"host")?;
    let by_id = map(f)?;
    let vendor = has(host.get(c"vendorSet")?, cli)?;
    let add_vendor = || -> Result<()> {
        let line = port(f, c"syntheticVendorProvider", &[cli])?;
        put(by_id, line.get(c"id")?, line)
    };
    if vendor && !cli.is_string("dsh")? && !cli.is_string("grok")? {
        add_vendor()?;
        return Ok(by_id);
    }
    let providers = f.get(c"providers")?;
    let app = call(providers, c"appTypeForCli", &[cli])?;
    let apps = if callable(providers.get(c"appTypesForCli")?)? {
        call(providers, c"appTypesForCli", &[cli])?
    } else if cli.is_string("opencode")? || cli.is_string("zcode")? {
        strings(f, &["claude", "codex"])?
    } else if app.truthy()? {
        array_of(f, &[app])?
    } else {
        array(f)?
    };
    let collect = |line: L<'a>| put(by_id, string(line.get(c"id")?)?, line);
    if apps.is_array()? && length(apps)? > 0 {
        let unique = f.global()?.get(c"Set")?.construct(&[apps])?;
        unique.for_each(|t| {
            let lines = call(providers, c"listProviders", &[t])?;
            if lines.is_array()? {
                lines.for_each(&collect)
            } else {
                collect(lines)
            }
        })?;
    } else {
        let lines = call(providers, c"listProviders", &[app])?;
        if lines.is_array()? {
            lines.for_each(&collect)?
        }
    }
    if cli.is_string("opencode")? && ids.truthy()? {
        ids.for_each(|id| {
            let key = cat(f, &[host.get(c"nativePrefix")?, id])?;
            if !has(by_id, key)? {
                put(
                    by_id,
                    key,
                    port(
                        f,
                        c"syntheticNativeOpenCodeProvider",
                        &[id, model_options(f, id)?],
                    )?,
                )?
            }
            Ok(())
        })?;
    }
    if vendor {
        add_vendor()?
    }
    Ok(by_id)
}
pub(super) fn entry<'a>(f: L<'a>, provider: L<'a>, entries: L<'a>) -> Result<L<'a>> {
    let cache = f.get(c"limitCache")?;
    if !cache.truthy()? || !provider.truthy()? {
        return null(f);
    }
    if !entries.nullish()? {
        let k = text(
            f,
            &format!(
                "{}:{}",
                s(provider.get(c"appType")?)?,
                s(provider.get(c"id")?)?
            ),
        )?;
        return or(entries.get_key(k)?, null(f)?);
    }
    Ok(f.catch(|| {
        call(
            cache,
            c"get",
            &[provider.get(c"appType")?, provider.get(c"id")?],
        )
    })?
    .unwrap_or(null(f)?))
}
fn pricing(f: L<'_>) -> Result<L<'_>> {
    if f.get(c"priceTable")?.undefined()? {
        let table = f
            .catch(|| port(f, c"sharedPriceTable", &[]))?
            .unwrap_or(null(f)?);
        f.set(c"priceTable", table)?;
    }
    f.get(c"priceTable")
}
pub(super) fn pool<'a>(
    f: L<'a>,
    session: L<'a>,
    selection: L<'a>,
    entries: L<'a>,
) -> Result<L<'a>> {
    let home = home_cli(session)?;
    let named = set(f)?;
    let configured = selection.get(c"candidates")?;
    configured.for_each(|c| {
        if or(c.get(c"cli")?, home)?.is_string("opencode")? {
            let id = port(f, c"nativeOpenCodeId", &[c.get(c"providerId")?])?;
            if !id.equals(null(f)?)? {
                call(named, c"add", &[id])?;
            }
        }
        Ok(())
    })?;
    let lanes = map(f)?;
    let base = array(f)?;
    let mut auto = false;
    configured.for_each(|c| {
        let cli = or(c.get(c"cli")?, home)?;
        if !has(lanes, cli)? {
            put(lanes, cli, lane(f, cli, named)?)?
        }
        let id = c.get(c"providerId")?;
        let provider = get(get(lanes, cli)?, id)?;
        let usage = entry(f, provider, entries)?;
        let model = or(
            c.get(c"model")?,
            or(provider.optional(c"model")?, null(f)?)?,
        )?;
        let limit = port(
            f,
            c"limitState",
            &[
                usage,
                fields(
                    f,
                    &[
                        ("now", clock(f)?),
                        ("staleAfterMs", f.get(c"staleAfterMs")?),
                        ("model", model),
                    ],
                )?,
            ],
        )?;
        let guard = f.get(c"quotaGuard")?;
        let decision = if guard.truthy()? && provider.truthy()? {
            f.catch(|| {
                let key = fields(
                    f,
                    &[
                        ("appType", provider.get(c"appType")?),
                        ("providerId", provider.get(c"id")?),
                    ],
                )?;
                if entries.nullish()? {
                    call(guard, c"check", &[key])
                } else {
                    call(guard, c"checkEntry", &[key, usage])
                }
            })?
            .unwrap_or(null(f)?)
        } else {
            null(f)?
        };
        let blocked = decision.optional(c"blocked")?.truthy()?;
        let candidate = copy(
            c,
            &[
                ("index", num(f, length(base)? as f64)?),
                ("provider", provider),
                ("providerName", or(provider.optional(c"name")?, id)?),
                ("protocol", port(f, c"protocolOf", &[provider])?),
                ("trustDomain", port(f, c"trustDomainOf", &[provider])?),
                ("model", model),
                (
                    "limitState",
                    if blocked {
                        text(f, "exhausted")?
                    } else {
                        limit.get(c"state")?
                    },
                ),
                (
                    "limitReason",
                    if blocked {
                        text(f, &format!("quota_guard_{}", s(decision.get(c"kind")?)?))?
                    } else {
                        limit.get(c"reason")?
                    },
                ),
                (
                    "usedPercent",
                    coalesce(limit.get(c"usedPercent")?, null(f)?)?,
                ),
                ("limitEntry", coalesce(usage, null(f)?)?),
                (
                    "modelOptions",
                    coalesce(provider.optional(c"modelOptions")?, array(f)?)?,
                ),
                ("cli", cli),
            ],
        )?
        .freeze()?;
        auto |= candidate.get(c"autoModel")?.truthy()?;
        push(base, candidate)
    })?;
    let routing = selection.get(c"routing")?;
    let smart = routing.truthy()?
        && (routing.get(c"provider")?.is_string("smart")?
            || routing.get(c"tiering")?.is_string("intelligence")?);
    let priced = !smart && routing.truthy()? && routing.get(c"tiering")?.is_string("price")?;
    let expands = !smart && routing.truthy()? && auto;
    let mut candidates = base;
    if priced || expands {
        let opts = fields(f, &[("priceTable", pricing(f)?)])?;
        if !priced {
            opts.set(c"requirePrice", flag(f, false)?)?
        }
        candidates = port(f, c"expandCandidates", &[base, opts])?;
    }
    let ladder = if priced {
        let ladder = port(f, c"priceLadder", &[candidates])?;
        let tiered = array(f)?;
        candidates.for_each(|c| {
            push(
                tiered,
                copy(c, &[("tier", call(ladder, c"tierOf", &[c])?)])?.freeze()?,
            )
        })?;
        candidates = tiered;
        ladder
    } else {
        fields(f, &[("tiers", null(f)?), ("byPrice", flag(f, expands)?)])?
    };
    fields(f, &[("candidates", candidates), ("ladder", ladder)])
}

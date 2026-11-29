use super::*;
fn providers(p: L<'_>) -> Result<L<'_>> {
    opts(p)?.get(c"providers")
}
fn app_type<'a>(p: L<'a>, cli: L<'a>) -> Result<L<'a>> {
    call(providers(p)?, c"appTypeForCli", &[cli])
}
fn global(cli: L<'_>) -> Result<bool> {
    Ok(matches!(
        cli.string()?.map(|s| s.to_string_lossy()).as_deref(),
        Some("opencode" | "zcode" | "kimi")
    ))
}
fn summary<'a>(p: L<'a>, app: L<'a>, id: L<'a>) -> Result<L<'a>> {
    if !id.truthy()? {
        return null(p);
    }
    Ok(p.catch(|| {
        call(
            opts(p)?.get(c"providerRouter")?,
            c"getProviderSummary",
            &[app, id],
        )
    })?
    .unwrap_or(null(p)?))
}
fn alias<'a>(p: L<'a>, app: L<'a>, id: L<'a>, model: L<'a>) -> Result<L<'a>> {
    let mapped = p.catch(|| {
        summary(p, app, id)?
            .optional(c"aliasMap")?
            .get_key(model)?
            .optional(c"model")
    })?;
    or(mapped.unwrap_or(null(p)?), model)
}
pub(super) fn history(p: L<'_>) -> Result<L<'_>> {
    let out = array(p)?;
    let records = opts(p)?.get(c"records")?;
    if !callable(records)? {
        return Ok(out);
    }
    let source = p.catch(|| records.call_plain(&[]))?.unwrap_or(null(p)?);
    if !source.truthy()? {
        return Ok(out);
    }
    let values = if callable(source.get(c"values")?)? {
        call(source, c"values", &[])?
    } else {
        source
    };
    p.catch(|| {
        let iterator = values
            .get_key(p.global()?.get(c"Symbol")?.get(c"iterator")?)?
            .call(values, &[])?;
        loop {
            let item = call(iterator, c"next", &[])?;
            if item.get(c"done")?.truthy()? {
                break;
            }
            let record = item.get(c"value")?;
            let model = record.optional(c"model")?;
            if !is_string(model)? {
                continue;
            }
            let model = call(model, c"trim", &[])?;
            if !model.truthy()? {
                continue;
            }
            let cli = or(record.get(c"cli")?, text(p, "claude")?)?;
            let mut id = or(record.get(c"provider")?, null(p)?)?;
            if id.truthy()? {
                let app = app_type(p, cli)?;
                let ps = providers(p)?;
                if app.truthy()?
                    && callable(ps.get(c"isOfficialProviderId")?)?
                    && p.catch(|| call(ps, c"isOfficialProviderId", &[app, id]))?
                        .is_some_and(|v| v.truthy().unwrap_or(false))
                {
                    id = null(p)?
                }
            }
            push(
                out,
                fields(p, &[("cli", cli), ("provider", id), ("model", model)])?,
            )?;
        }
        Ok(())
    })?;
    Ok(out)
}
fn official<'a>(p: L<'a>, app: L<'a>) -> Result<L<'a>> {
    if eq(app, "claude")? {
        let claude = root(p)?.get(c"claudeModels")?;
        if let Some(v) = p.catch(|| call(claude, c"listClaudeModelsSync", &[]))? {
            return Ok(v);
        }
        let out = array(p)?;
        let fallback = claude.get(c"CLAUDE_MODELS_FALLBACK")?;
        for i in 0..length(fallback)? {
            push(out, fallback.element(i)?.get(c"model")?)?
        }
        return Ok(out);
    }
    if eq(app, "codex")? {
        if let Some(v) = p.catch(|| call(providers(p)?, c"readCodexOfficialModels", &[]))? {
            return Ok(v);
        }
    }
    array(p)
}
fn resolve<'a>(
    p: L<'a>,
    kind: &str,
    cli: L<'a>,
    app: L<'a>,
    id: L<'a>,
    info: L<'a>,
    extra: L<'a>,
) -> Result<L<'a>> {
    let real = info.truthy()?;
    let official_provider = real && info.get(c"isOfficial")?.is_true()?;
    let payload = if real {
        let model = info.get(c"model")?;
        let models = info.get(c"modelOptions")?;
        let out = array(p)?;
        if models.is_array()? {
            for i in 0..length(models)? {
                let v = models.element(i)?;
                if is_string(v)? && v.truthy()? {
                    push(out, v)?
                }
            }
        }
        fields(
            p,
            &[
                (
                    "model",
                    if is_string(model)? && model.truthy()? {
                        model
                    } else {
                        null(p)?
                    },
                ),
                ("modelOptions", out),
                ("aliasOnly", flag(p, info.get(c"aliasOnly")?.is_true()?)?),
                ("official", flag(p, official_provider)?),
            ],
        )?
    } else {
        null(p)?
    };
    let wire = providers(p)?.get(c"WIRE_DEFAULT_MODEL")?;
    let request = fields(
        p,
        &[
            ("kind", text(p, kind)?),
            ("cli", cli),
            ("appType", or(app, null(p)?)?),
            ("providerId", id),
            (
                "historyProviderId",
                if official_provider { null(p)? } else { id },
            ),
            ("provider", payload),
            ("models", official(p, app)?),
            (
                "wireDefaultModel",
                if is_string(wire)? { wire } else { null(p)? },
            ),
        ],
    )?;
    request.spread_from(extra)?;
    p.get(c"resolve")?.call_plain(&[request])
}
pub(super) fn effective<'a>(p: L<'a>, session: L<'a>) -> Result<L<'a>> {
    if !session.truthy()? {
        return null(p);
    }
    let cli = session.get(c"cli")?;
    let app = app_type(p, cli)?;
    let global = global(cli)?;
    let model = session.get(c"model")?;
    if !app.truthy()? && !global {
        return if model.truthy()? {
            Ok(model)
        } else {
            or(session.get(c"reportedModel")?, null(p)?)
        };
    }
    let lookup = if global { undef(p)? } else { app };
    let id = or(session.get(c"provider")?, null(p)?)?;
    if model.truthy()? {
        return if id.truthy()? && !eq(cli, "zcode")? {
            alias(p, lookup, id, model)
        } else {
            Ok(model)
        };
    }
    resolve(
        p,
        "effective",
        or(cli, text(p, "claude")?)?,
        app,
        id,
        summary(p, lookup, id)?,
        fields(
            p,
            &[
                (
                    "reportedModel",
                    or(session.get(c"reportedModel")?, null(p)?)?,
                ),
                ("globalProviderCli", flag(p, global)?),
            ],
        )?,
    )
}
pub(super) fn subagent<'a>(p: L<'a>, sub: L<'a>, serialize: bool) -> Result<L<'a>> {
    let id = sub.optional(c"providerId")?;
    let model = sub.optional(c"model")?;
    if !id.truthy()? || !model.truthy()? {
        return null(p);
    }
    let effective = alias(p, text(p, "claude")?, id, model)?;
    if !serialize {
        return Ok(effective);
    }
    let out = fields(
        p,
        &[
            ("providerId", id),
            ("model", model),
            ("effectiveModel", effective),
        ],
    )?;
    if sub.get(c"inherited")?.is_true()? {
        out.set(c"inherited", flag(p, true)?)?
    }
    Ok(out)
}
pub(super) fn provider_default<'a>(p: L<'a>, app: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let id = or(id, null(p)?)?;
    resolve(
        p,
        "providerDefault",
        text(p, if eq(app, "codex")? { "codex" } else { "claude" })?,
        app,
        id,
        summary(p, app, id)?,
        obj(p)?,
    )
}
pub(super) fn property<'a>(p: L<'a>, session: L<'a>, name: bool) -> Result<L<'a>> {
    let id = session.optional(c"provider")?;
    if !id.truthy()? {
        return null(p);
    }
    let cli = session.get(c"cli")?;
    let app = app_type(p, cli)?;
    let global = global(cli)?;
    if !app.truthy()? && !global {
        return null(p);
    }
    let key = if name { c"name" } else { c"baseUrl" };
    let v = p
        .catch(|| summary(p, if global { undef(p)? } else { app }, id)?.optional(key))?
        .unwrap_or(null(p)?);
    or(v, if name { id } else { null(p)? })
}

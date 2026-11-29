use super::*;
fn limit<'a>(o: L<'a>, entry: L<'a>, now: f64, stale: f64) -> Result<L<'a>> {
    let value = o.catch(|| {
        if !entry.truthy()? {
            return null(o);
        }
        let result = pick(
            entry,
            &[
                c"kind",
                c"status",
                c"summary",
                c"summaryText",
                c"fetchedAt",
                c"updatedAt",
                c"lastError",
                c"lastErrorAt",
            ],
        )?;
        let fetched = entry.get(c"fetchedAt")?;
        result.set(
            c"stale",
            flag(o, !fetched.nullish()? && now - fetched.number()? > stale)?,
        )?;
        Ok(result)
    })?;
    Ok(value.unwrap_or(null(o)?))
}
fn models<'a>(o: L<'a>, item: L<'a>, target: L<'a>) -> Result<L<'a>> {
    let vals = or(
        target.get(c"modelOptions")?,
        or(item.get(c"modelOptions")?, array(o)?)?,
    )?;
    let cache = d(o)?.get(c"codexModelsRuntime")?;
    if !vals.get(c"length")?.truthy()?
        && item.get(c"appType")?.is_string("codex")?
        && item.get(c"isOfficial")?.truthy()?
        && cache.truthy()?
    {
        let id = item.get(c"id")?;
        let global =
            item.get(c"activeAccountId")?.is_string("global")? || id.is_string("codex-official")?;
        let cached = if callable(cache.get(c"peekProvider")?)? {
            call(cache, c"peekProvider", &[id])?
        } else if global && callable(cache.get(c"peek")?)? {
            call(cache, c"peek", &[])?
        } else {
            null(o)?
        };
        let rows = cached.optional(c"models")?;
        if rows.is_array()? {
            let out = array(o)?;
            rows.for_each(|i| {
                let m = i.optional(c"model")?;
                if m.truthy()? {
                    push(out, m)?
                }
                Ok(())
            })?;
            if length(out)? > 0 {
                return Ok(out);
            }
        }
    }
    Ok(vals)
}
fn list_providers<'a>(o: L<'a>, protocol: &str, limits: L<'a>) -> Result<L<'a>> {
    let deps = d(o)?;
    let providers = deps.get(c"providers")?;
    let now = o.get(c"now")?.call_plain(&[])?.number()?;
    let mut stale = deps.get(c"limitCacheStaleMs")?;
    if !stale.truthy()? {
        stale = num(
            o,
            root(o)?
                .get(c"env")?
                .get(c"MULTICC_LIMIT_CACHE_STALE_MS")?
                .number()?,
        )?;
        if !stale.truthy()? {
            stale = root(o)?.get(c"staleMs")?
        }
    }
    let out = array(o)?;
    call(
        providers,
        c"listProviders",
        &[text(
            o,
            if protocol == "openai" {
                "codex"
            } else {
                "claude"
            },
        )?],
    )?
    .for_each(|item| {
        let id = item.get(c"id")?;
        let target = target(o, text(o, protocol)?, id)?;
        let cached = if deps.get(c"providerLimitCache")?.truthy()? {
            o.catch(|| {
                let key = cat(o, &[item.get(c"appType")?, text(o, ":")?, id])?;
                limit(o, limits.get_key(key)?, now, stale.number()?)
            })?
            .unwrap_or(null(o)?)
        } else {
            null(o)?
        };
        let models = models(o, item, target)?;
        let available = target.get(c"available")?.truthy()?;
        let entry = fields(
            o,
            &[
                ("id", id),
                ("name", item.get(c"name")?),
                ("modelOptions", models),
                (
                    "wireApi",
                    or(
                        target.get(c"wireApi")?,
                        or(item.get(c"wireApi")?, null(o)?)?,
                    )?,
                ),
                ("available", flag(o, available)?),
                (
                    "unavailableReason",
                    if available {
                        null(o)?
                    } else {
                        target.get(c"reason")?
                    },
                ),
                ("limit", cached),
            ],
        )?;
        if available {
            push(out, entry)?
        }
        Ok(())
    })?;
    Ok(out)
}
fn render<'a>(o: L<'a>, res: L<'a>, limits: L<'a>) -> Result<L<'a>> {
    let service = d(o)?.get(c"getCliAvailability")?;
    let a = if callable(service)? {
        service.call_plain(&[])?
    } else {
        null(o)?
    };
    let availability = if a.truthy()? {
        fields(
            o,
            &[
                (
                    "claude",
                    flag(o, a.get(c"claude")?.optional(c"available")?.truthy()?)?,
                ),
                (
                    "codex",
                    flag(o, a.get(c"codex")?.optional(c"available")?.truthy()?)?,
                ),
            ],
        )?
    } else {
        null(o)?
    };
    let protocols = array(o)?;
    for (id, name) in [
        ("anthropic", "Anthropic Messages"),
        ("openai", "OpenAI Responses / Chat Completions"),
    ] {
        push(
            protocols,
            fields(o, &[("id", text(o, id)?), ("name", text(o, name)?)])?,
        )?
    }
    let lists = fields(
        o,
        &[
            ("anthropic", list_providers(o, "anthropic", limits)?),
            ("openai", list_providers(o, "openai", limits)?),
        ],
    )?;
    send(
        res,
        None,
        copy(
            o.get(c"config")?,
            &[
                ("cliAvailability", availability),
                ("protocols", protocols),
                ("providersByProtocol", lists),
            ],
        )?,
    )?;
    undef(o)
}
pub(super) fn get_config<'a>(o: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let res = a[1];
    async_result(o, || {
        let cache = d(o)?.get(c"providerLimitCache")?;
        if !cache.truthy()? {
            return render(o, res, obj(o)?);
        }
        let snapshot = invoke(cache, c"snapshot", &[])?;
        let entries = then(snapshot, o, |o, a| or(a[0].get(c"entries")?, obj(o)?))?;
        let restored = recover(entries, o, |o, _| obj(o))?;
        then(
            restored,
            fields(o, &[("owner", o), ("res", res)])?,
            |c, a| render(c.get(c"owner")?, c.get(c"res")?, a[0]),
        )
    })
}
pub(super) fn set_config<'a>(o: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let res = a[1];
    let body = or(a[0].get(c"body")?, obj(o)?)?;
    let id = body.get(c"providerId")?;
    let model = body.get(c"model")?;
    let protocol = call(
        string(or(body.get(c"protocol")?, text(o, "")?)?)?,
        c"toLowerCase",
        &[],
    )?;
    if !protocol.is_string("openai")? && !protocol.is_string("anthropic")? {
        return error(res, 400, "protocol 必须是 anthropic 或 openai", true);
    }
    if !id.truthy()? {
        return error(res, 400, "请选择 Provider", true);
    }
    let target = target(o, protocol, string(id)?)?;
    if !target.get(c"available")?.truthy()? {
        let why = safe(root(o)?, target.get(c"reason")?, text(o, "不可用")?)?;
        return error(
            res,
            400,
            &format!("Provider 不支持 {} HTTP 调用：{}", s(protocol)?, s(why)?),
            true,
        );
    }
    let mut selected = if model.truthy()? {
        call(string(model)?, c"trim", &[])?
    } else {
        null(o)?
    };
    if !selected.truthy()? {
        selected = target.get(c"model")?
    }
    if !selected.truthy()? {
        selected = target.get(c"modelOptions")?.optional(c"0")?
    }
    if !selected.truthy()? {
        return error(res, 400, "请选择模型", true);
    }
    let cfg = o.get(c"config")?;
    cfg.set(c"protocol", protocol)?;
    cfg.set(c"providerId", string(id)?)?;
    cfg.set(c"model", selected)?;
    save_aux(o)?;
    let wire = target.get(c"wireApi")?;
    call(
        o.get(c"logger")?,
        c"log",
        &[text(
            o,
            &format!(
                "[multicc/aux] config updated: protocol={} wire={} provider={} model={}",
                s(protocol)?,
                s(wire)?,
                s(id)?,
                s(selected)?
            ),
        )?],
    )?;
    send(
        res,
        None,
        merged(
            o,
            &[
                fields(o, &[("ok", flag(o, true)?)])?,
                cfg,
                fields(o, &[("wireApi", wire)])?,
            ],
        )?,
    )?;
    undef(o)
}

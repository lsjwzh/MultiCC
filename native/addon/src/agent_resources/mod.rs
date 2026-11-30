use crate::event_push_ports::util::*;
use napi_derive::napi;

fn load(p: L<'_>) -> Result<L<'_>> {
    let cache = p.get(c"cache")?;
    if cache.truthy()? || p.get(c"failed")?.is_true()? {
        return Ok(cache);
    }
    let deps = p.get(c"deps")?;
    match p.catch(|| {
        parse(call(
            deps.get(c"fs")?,
            c"readFileSync",
            &[deps.get(c"presetsFile")?, text(p, "utf8")?],
        )?)
    })? {
        Some(v) => {
            p.set(c"cache", v)?;
            Ok(v)
        }
        None => {
            p.set(c"failed", flag(p, true)?)?;
            null(p)
        }
    }
}
fn commander<'a>(p: L<'a>, v: L<'a>) -> Result<L<'a>> {
    copy(v,&[("description",text(p,"Route-first workspace entrypoint: prefers Worker routing while allowing light local analysis.")?),
        ("vibe",text(p,"Prefers durable worker routing, but may handle lightweight planning or checks itself.")?),
        ("prompt",p.get(c"commander")?.get(c"COMMANDER_ROUTER_PROMPT")?),("defaultEffort",text(p,"high")?),
        ("defaultModelNote",text(p,"route-first role; host enforces delivery and worker scaling")?)])
}
fn commander_id(p: L<'_>) -> Result<L<'_>> {
    p.get(c"commander")?.get(c"AGENT_COMMANDER_PRESET_ID")
}
fn find<'a>(p: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let data = load(p)?;
    if !data.truthy()? {
        return null(p);
    }
    let rows = or(data.get(c"presets")?, array(p)?)?;
    for i in 0..length(rows)? {
        let row = rows.element(i)?;
        if row.get(c"id")?.equals(id)? {
            return if id.equals(commander_id(p)?)? {
                commander(p, row)
            } else {
                Ok(row)
            };
        }
    }
    null(p)
}
fn provider<'a>(p: L<'a>, v: L<'a>, cli: L<'a>) -> Result<L<'a>> {
    let key = s(call(
        string(fallback(v.get(c"defaultProviderKey")?, "".into())?)?,
        c"toLowerCase",
        &[],
    )?)?;
    let model = call(
        string(fallback(v.get(c"defaultModel")?, "".into())?)?,
        c"trim",
        &[],
    )?;
    let rows = call(p.get(c"deps")?.get(c"providers")?, c"listProviders", &[cli])?;
    if key != "openai-codex" && key != "xf-maas-coding" {
        return null(p);
    }
    let mut fallback_id = null(p)?;
    for i in 0..length(rows)? {
        let r = rows.element(i)?;
        let name = s(fallback(r.get(c"name")?, "".into())?)?.to_lowercase();
        let opts = or(r.get(c"modelOptions")?, array(p)?)?;
        if key == "openai-codex" {
            if name.contains("openai") || name.contains("官方") || name.contains("official") {
                return r.get(c"id");
            }
            if fallback_id.nullish()? {
                for j in 0..length(opts)? {
                    if s(opts.element(j)?)?
                        .to_ascii_lowercase()
                        .starts_with("gpt-")
                    {
                        fallback_id = r.get(c"id")?;
                        break;
                    }
                }
            }
        } else {
            if model.truthy()? && contains(opts, model)? {
                return r.get(c"id");
            }
            if fallback_id.nullish()?
                && (name.contains("讯飞") || name.contains("xf") || name.contains("maas"))
            {
                fallback_id = r.get(c"id")?;
            }
        }
    }
    Ok(fallback_id)
}
fn enrich<'a>(p: L<'a>, v: L<'a>) -> Result<L<'a>> {
    if !object(v)? {
        return Ok(v);
    }
    let cli = text(
        p,
        if v.get(c"defaultCli")?.is_string("claude")? {
            "claude"
        } else {
            "codex"
        },
    )?;
    let id = provider(p, v, cli)?;
    let name = if id.truthy()? {
        let info = call(
            p.get(c"deps")?.get(c"providerRouter")?,
            c"getProviderSummary",
            &[cli, id],
        )?;
        or(info.optional(c"name")?, id)?
    } else {
        null(p)?
    };
    copy(
        v,
        &[("defaultProviderId", id), ("defaultProviderName", name)],
    )
}
fn presets<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let data = load(p)?;
    let out = fields(p, &[("ok", flag(p, data.truthy()?)?)])?;
    if !data.truthy()? {
        return Ok(out);
    }
    let rows = or(data.get(c"presets")?, array(p)?)?;
    let list = array(p)?;
    for i in 0..length(rows)? {
        let row = rows.element(i)?;
        let raw = if row.get(c"id")?.equals(commander_id(p)?)? {
            find(p, commander_id(p)?)?
        } else {
            row
        };
        let dto = spread(enrich(p, raw)?)?;
        dto.delete(c"prompt")?;
        push(list, dto)?;
    }
    for key in [c"source", c"version", c"generatedAt"] {
        out.set(key, data.get(key)?)?;
    }
    for key in [c"categories", c"featured"] {
        out.set(key, or(data.get(key)?, array(p)?)?)?;
    }
    out.set(c"presets", list)?;
    Ok(out)
}
fn remove<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let deps = p.get(c"deps")?;
    match call(deps, c"removeClaudeHistorySession", a) {
        Ok(result) => {
            if result.truthy()? && result.get(c"ok")?.truthy()? {
                fields(
                    p,
                    &[("ok", flag(p, true)?), ("freed", result.get(c"freed")?)],
                )
            } else {
                fields(
                    p,
                    &[
                        ("ok", flag(p, false)?),
                        (
                            "error",
                            if result.truthy()? {
                                result.get(c"error")?
                            } else {
                                result
                            },
                        ),
                    ],
                )
            }
        }
        Err(e) => {
            let ex = caught_value(p, e)?;
            if callable(deps.get(c"reportError")?)? {
                deps.catch(|| {
                    call(
                        deps,
                        c"reportError",
                        &[
                            ex,
                            fields(p, &[("operation", text(p, "claude_history_delete")?)])?,
                        ],
                    )
                })?;
            }
            fields(p, &[("ok", flag(p, false)?), ("threw", flag(p, true)?)])
        }
    }
}
fn create<'a>(constants: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let deps = a[0];
    let reason = if !object(deps)? {
        Some("dependencies are required")
    } else if !deps.get(c"fs")?.truthy()? || !deps.get(c"presetsFile")?.truthy()? {
        Some("preset storage is required")
    } else if !callable(deps.get(c"providers")?.optional(c"listProviders")?)? {
        Some("providers.listProviders is required")
    } else if !callable(
        deps.get(c"providerRouter")?
            .optional(c"getProviderSummary")?,
    )? {
        Some("providerRouter.getProviderSummary is required")
    } else {
        None
    };
    if let Some(r) = reason {
        return Err(deps.type_error(&format!("[agent-resources] {r}")));
    }
    for name in [
        "listInstalledSkills",
        "listClaudeHistory",
        "removeClaudeHistorySession",
    ] {
        if !callable(deps.get_key(text(deps, name)?)?)? {
            return Err(deps.type_error(&format!("[agent-resources] {name} is required")));
        }
    }
    let p = fields(
        deps,
        &[
            ("deps", deps),
            ("commander", constants),
            ("cache", null(deps)?),
        ],
    )?;
    methods(
        p,
        &[
            ("agentPreset", 1, |p, a| enrich(p, find(p, a[0])?)),
            ("agentCommanderPreset", 0, |p, _| find(p, commander_id(p)?)),
            ("agentCommanderPrompt", 0, |p, _| {
                coalesce(find(p, commander_id(p)?)?.optional(c"prompt")?, null(p)?)
            }),
            ("installedSkills", 0, |p, _| {
                call(p.get(c"deps")?, c"listInstalledSkills", &[])
            }),
            ("presetsList", 0, presets),
            ("presetLookup", 1, |p, a| {
                let available = load(p)?.truthy()?;
                let out = fields(p, &[("ok", flag(p, available)?)])?;
                if available {
                    let v = enrich(p, find(p, a[0])?)?;
                    out.set(c"found", flag(p, v.truthy()?)?)?;
                    if v.truthy()? {
                        out.set(c"preset", v)?;
                    }
                }
                Ok(out)
            }),
            ("claudeSessions", 0, |p, _| {
                call(p.get(c"deps")?, c"listClaudeHistory", &[])
            }),
            ("removeClaudeSession", 2, remove),
        ],
    )?
    .freeze()
}
#[napi]
pub fn agent_resources_api(env: Env, anchor: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, anchor);
    let constants = parse(text(p, include_str!("commander.json"))?)?;
    let api = methods(constants, &[("createAgentResourcesRuntime", 1, create)])?;
    api.spread_from(constants)?;
    Ok(api.raw())
}

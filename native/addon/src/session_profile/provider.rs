use super::*;
fn failure<'a>(p: L<'a>, value: L<'a>) -> Result<L<'a>> {
    fields(p, &[("errorBody", value)])
}
pub(super) fn validate(p: L<'_>) -> Result<L<'_>> {
    let b = body(p)?;
    let v = session(p)?;
    let hs = !b.get(c"providerSelection")?.undefined()?;
    let hp = !b.get(c"provider")?.undefined()?;
    let mut selection = null(p)?;
    let mut primary = null(p)?;
    let mut provider = null(p)?;
    if hs {
        selection = port(
            p,
            c"validateSelection",
            &[
                b.get(c"providerSelection")?,
                fields(
                    p,
                    &[("cli", cli(v)?), ("providers", deps(p)?.get(c"providers")?)],
                )?,
            ],
        )?;
        if !selection.get(c"ok")?.truthy()? {
            return failure(
                p,
                fields(
                    p,
                    &[
                        ("error", selection.get(c"error")?),
                        ("code", selection.get(c"code")?),
                    ],
                )?,
            );
        }
        primary = port(p, c"primaryCandidate", &[selection.get(c"value")?, cli(v)?])?;
    }
    if hp {
        provider = dep(
            p,
            c"validProviderId",
            &[cli(v)?, trim(b.get(c"provider")?)?],
        )?;
        if !provider.get(c"ok")?.truthy()? {
            return failure(p, fields(p, &[("error", text(p, "invalid provider")?)])?);
        }
    }
    let fallback = if hp {
        provider.get(c"value")?
    } else {
        primary.optional(c"providerId")?
    };
    if selection.optional(c"value")?.truthy()? {
        let mut found = false;
        selection
            .get(c"value")?
            .get(c"candidates")?
            .for_each(|candidate| {
                if candidate.get(c"enabled")?.truthy()?
                    && candidate.get(c"providerId")?.equals(fallback)?
                {
                    found = true;
                }
                Ok(())
            })?;
        if !found {
            return failure(
                p,
                fields(
                    p,
                    &[(
                        "error",
                        text(p, "Auto Provider fallback must be an enabled candidate")?,
                    )],
                )?,
            );
        }
    }
    fields(
        p,
        &[
            ("selection", selection),
            ("primary", primary),
            ("provider", provider),
        ],
    )
}
fn vendor<'a>(p: L<'a>, id: L<'a>) -> Result<L<'a>> {
    port(p, c"vendorOf", &[id])
}
fn require_route<'a>(p: L<'a>, to: L<'a>) -> Result<()> {
    let v = session(p)?;
    let route = fields(
        p,
        &[
            ("logicalSessionId", v.get(c"id")?),
            ("nativeSessionId", v.get(c"cliSessionId")?),
            ("fromProviderId", v.get(c"provider")?),
            ("toProviderId", to),
        ],
    )?;
    let on = p.get(c"onRoute")?;
    if on.truthy()? {
        on.call_plain(&[route])?;
    } else if !preview(p)? {
        return Err(error_value(p, "Codex route was not prepared")?.throw_error());
    }
    Ok(())
}
pub(super) fn apply(p: L<'_>) -> Result<Option<L<'_>>> {
    let b = body(p)?;
    let v = session(p)?;
    let prepared = p.get(c"prepared")?;
    let providers = deps(p)?.get(c"providers")?;
    let hs = !b.get(c"providerSelection")?.undefined()?;
    let hp = !b.get(c"provider")?.undefined()?;
    if hs {
        let selection = prepared.get(c"selection")?.get(c"value")?;
        let primary = prepared.get(c"primary")?;
        v.set(c"providerSelection", selection)?;
        if primary.truthy()? && !hp {
            let id = primary.get(c"providerId")?;
            if codex(v)? && v.get(c"cliSessionId")?.truthy()? && !v.get(c"provider")?.equals(id)? {
                require_route(p, id)?;
            }
            v.set(
                c"provider",
                if !vendor(p, id)?.equals(null(p)?)? {
                    null(p)?
                } else {
                    id
                },
            )?;
            let model = primary.get(c"model")?;
            let model = if model.truthy()? {
                model
            } else {
                call(
                    deps(p)?.get(c"providerRouterRuntime")?,
                    c"getProviderSummary",
                    &[undef(p)?, id],
                )?
                .optional(c"model")?
            };
            v.set(c"model", or(model, null(p)?)?)?;
        }
        if cli(v)?.is_string("claude")? {
            close(p)?;
        }
        let label = if selection.truthy()? {
            let mut count = 0;
            selection.get(c"candidates")?.for_each(|i| {
                if i.get(c"enabled")?.truthy()? {
                    count += 1;
                }
                Ok(())
            })?;
            cat(
                p,
                &[
                    text(p, "Auto (")?,
                    selection.get(c"protocol")?,
                    text(p, ", ")?,
                    num(p, count as f64)?,
                    text(p, " candidates)")?,
                ],
            )?
        } else {
            text(p, "手动 Provider")?
        };
        event(p, "session_provider_selection_changed", arrow(p, label)?)?;
    }
    if hp {
        let id = prepared.get(c"provider")?.get(c"value")?;
        let prev = v.get(c"provider")?;
        if !hs {
            v.set(c"providerSelection", null(p)?)?;
        }
        let session_cli = cli(v)?;
        let app = call(providers, c"appTypeForCli", &[session_cli])?;
        let global = session_cli.is_string("opencode")? || session_cli.is_string("zcode")?;
        let summary = if id.truthy()? {
            call(
                deps(p)?.get(c"providerRouterRuntime")?,
                c"getProviderSummary",
                &[if global { undef(p)? } else { app }, id],
            )?
        } else {
            null(p)?
        };
        let default = if global {
            let m = summary.optional(c"model")?;
            if m.truthy()? {
                m
            } else {
                or(summary.optional(c"modelOptions")?.optional(c"0")?, null(p)?)?
            }
        } else {
            policy(p, c"providerDefaultModel", &[app, id])?
        };
        let validation = if global && !id.truthy()? {
            null(p)?
        } else {
            or(summary.optional(c"appType")?, app)?
        };
        if (app.truthy()? || global)
            && (b.get(c"model")?.undefined()?
                || (app.is_string("codex")? && id.truthy()? && !v.get(c"model")?.truthy()?))
        {
            v.set(c"model", or(default, null(p)?)?)?;
        } else if validation.truthy()?
            && !call(
                providers,
                c"modelValidForProvider",
                &[validation, id, v.get(c"model")?, summary],
            )?
            .truthy()?
        {
            let stale = v.get(c"model")?;
            v.set(c"model", or(default, null(p)?)?)?;
            event(
                p,
                "session_model_changed",
                cat(
                    p,
                    &[
                        arrow(p, or(v.get(c"model")?, text(p, "默认")?)?)?,
                        text(p, "（")?,
                        stale,
                        text(p, " 与新 Provider 不兼容，已自动替换）")?,
                    ],
                )?,
            )?;
        }
        if app.is_string("codex")?
            && summary.optional(c"isOfficial")?.truthy()?
            && !v.get(c"model")?.truthy()?
            && v.get(c"cliSessionId")?.truthy()?
        {
            return Ok(Some(reject(p,fields(p,&[("code",text(p,"codex_official_model_required")?),("error",text(p,"切换到 Codex 官方线路前，请选择一个官方模型；当前未获取到官方默认模型，不能沿用原会话模型。")?)])?)?));
        }
        if codex(v)? && v.get(c"cliSessionId")?.truthy()? && !prev.equals(id)? {
            require_route(p, id)?;
        }
        v.set(
            c"provider",
            if !vendor(p, id)?.equals(null(p)?)? {
                null(p)?
            } else {
                id
            },
        )?;
        if cli(v)?.is_string("claude")? {
            close(p)?;
        }
        let pname = if id.truthy()? {
            let vendor = vendor(p, id)?;
            if !vendor.equals(null(p)?)? {
                port(p, c"vendorName", &[vendor.get(c"cli")?])?
            } else {
                let oc = port(p, c"openCodeId", &[id])?;
                if !oc.equals(null(p)?)? {
                    port(p, c"openCodeName", &[oc])?
                } else {
                    or(summary.optional(c"name")?, id)?
                }
            }
        } else {
            text(
                p,
                if session_cli.is_string("zcode")? {
                    "ZCode 原生 / Coding Plan"
                } else if app.truthy()? {
                    "默认登录"
                } else {
                    "厂商客户端设置"
                },
            )?
        };
        event(p, "session_provider_changed", arrow(p, pname)?)?;
        p.catch(|| {
            let ts = dep(p, c"getTaskState", &[v])?;
            if ts.truthy()? && (ts.get(c"goal")?.truthy()? || ts.get(c"classifyState")?.truthy()?) {
                let e = fields(
                    p,
                    &[
                        ("type", text(p, "task_state")?),
                        ("goal", or(ts.get(c"goal")?, text(p, "")?)?),
                        (
                            "taskShortCode",
                            port(p, c"taskShortCode", &[ts.get(c"taskId")?])?,
                        ),
                        ("phase", or(ts.get(c"phase")?, text(p, "idle")?)?),
                        ("classifyState", or(ts.get(c"classifyState")?, null(p)?)?),
                        (
                            "goalState",
                            if port(p, c"isGoalState", &[ts.get(c"goalState")?])?.truthy()? {
                                ts.get(c"goalState")?
                            } else {
                                null(p)?
                            },
                        ),
                    ],
                )?;
                e.spread_from(port(p, c"staleness", &[])?)?;
                broadcast(p, true, e)?;
            }
            undef(p)
        })?;
    }
    Ok(None)
}

use super::*;
pub(super) fn run(p: L<'_>) -> Result<L<'_>> {
    let v = if preview(p)? {
        p.get(c"preview")?
    } else {
        get(
            deps(p)?.get(c"persistedSessions")?,
            p.get(c"req")?.get(c"params")?.get(c"id")?,
        )?
    };
    if !v.truthy()? {
        return bad(p, 404, "session not found");
    }
    let p = copy(
        p,
        &[
            ("session", v),
            (
                "effects",
                if preview(p)? {
                    obj(p)?
                } else {
                    pick(
                        p.get(c"rawDeps")?,
                        &[c"appendEvent", c"workspaceBroadcast", c"chatBroadcast"],
                    )?
                },
            ),
        ],
    )?;
    let b = body(p)?;
    if system(v)? {
        return bad(p, 400, "system session cannot be renamed");
    }
    if !b.get(c"cli")?.undefined()? {
        return bad(
            p,
            400,
            "cli cannot be changed with PATCH; use POST /api/sessions/:id/switch-cli",
        );
    }
    for key in [c"claudeWorkflow", c"preferSubtasks"] {
        let val = b.get(key)?;
        if !val.undefined()? && val.kind()? != sys::ValueType::napi_boolean {
            return bad(p, 400, &format!("invalid {}", key.to_string_lossy()));
        }
    }
    let mut route_mutation = false;
    for key in [
        "model",
        "effort",
        "claudeWorkflow",
        "preferSubtasks",
        "agent",
        "rolePrompt",
        "provider",
        "providerSelection",
        "subagent",
    ] {
        route_mutation |= own(or(b, obj(p)?)?, text(p, key)?)?;
    }
    let cli_accounts_mutation = own(or(b, obj(p)?)?, text(p, "cliAccounts")?)?;
    let p = copy(
        p,
        &[
            ("routeMutation", flag(p, route_mutation)?),
            ("cliAccountsMutation", flag(p, cli_accounts_mutation)?),
        ],
    )?;
    if !preview(p)?
        && route_mutation
        && (v.get(c"pendingConfiguration")?.truthy()? || busy(p, v.get(c"id")?)?)
    {
        let draft = desired(p, v)?;
        let f = capture(p)?;
        run(copy(p, &[("preview", draft), ("res", f.get(c"res")?)])?)?;
        if f.get(c"status")?.number()? != 200. {
            return reply(p, f.get(c"status")?.number()? as u16, f.get(c"body")?);
        }
        let frame = copy(p, &[("draft", draft)])?;
        call(
            deps(p)?.get(c"sessionPersistence")?,
            c"mutate",
            &[
                text(p, "http.stage-session-configuration")?,
                function(frame, "stage", 0, 0, |p, _| {
                    let v = session(p)?;
                    let b = body(p)?;
                    let draft = p.get(c"draft")?;
                    for key in [
                        "label",
                        "memory",
                        "autoContinue",
                        "autoCommit",
                        "cliAccounts",
                    ] {
                        let key = text(p, key)?;
                        if own(b, key)? {
                            v.set_key(key, draft.get_key(key)?)?;
                        }
                    }
                    native(
                        p,
                        c"sessionPendingStageConfiguration",
                        &[
                            v,
                            draft,
                            fields(
                                p,
                                &[(
                                    "fresh",
                                    flag(
                                        p,
                                        v.get(c"pendingConfiguration")?
                                            .optional(c"fresh")?
                                            .is_true()?,
                                    )?,
                                )],
                            )?,
                            ports(p)?.get(c"assign")?,
                        ],
                    )
                })?,
            ],
        )?;
        let e = fields(
            p,
            &[
                ("type", text(p, "session_configuration_pending")?),
                ("sessionId", v.get(c"id")?),
                ("pendingConfiguration", v.get(c"pendingConfiguration")?),
            ],
        )?;
        broadcast(p, true, e)?;
        broadcast(p, false, e)?;
        event(
            p,
            "session_configuration_pending",
            text(p, "AI 配置已保存，下一轮生效")?,
        )?;
        let result = merged(
            p,
            &[
                f.get(c"body")?,
                native(p, c"sessionPendingReadConfiguration", &[v])?,
            ],
        )?;
        result.spread_from(fields(
            p,
            &[
                ("cli", v.get(c"cli")?),
                ("effectiveModel", policy(p, c"effectiveSessionModel", &[v])?),
                (
                    "effectiveEffort",
                    policy(p, c"effectiveSessionEffort", &[v])?,
                ),
                ("pendingConfiguration", v.get(c"pendingConfiguration")?),
                ("deferred", flag(p, true)?),
                ("appliesOn", text(p, "next_turn")?),
            ],
        )?)?;
        return reply(p, 200, result);
    }
    let prepared = provider::validate(p)?;
    if prepared.get(c"errorBody")?.truthy()? {
        return reply(p, 400, prepared.get(c"errorBody")?);
    }
    let mutation = if preview(p)? {
        undef(p)?
    } else {
        call(
            deps(p)?.get(c"sessionPersistence")?,
            c"begin",
            &[text(p, "http.patch-session")?],
        )?
    };
    let previous = port(p, c"selectionKey", &[v.get(c"providerSelection")?])?;
    let p = copy(
        p,
        &[
            ("mutation", mutation),
            ("prepared", prepared),
            ("previousSelectionKey", previous),
        ],
    )?;
    match apply(p) {
        Ok(value) => Ok(value),
        Err(e) => {
            let cause = caught_value(p, e)?;
            rollback(p)?;
            Err(cause.throw_error())
        }
    }
}
fn apply(p: L<'_>) -> Result<L<'_>> {
    let v = session(p)?;
    let b = body(p)?;
    if !b.get(c"label")?.undefined()? {
        let label = trim(b.get(c"label")?)?;
        if length(label)? > 80 {
            return invalid(p, "label too long (max 80)");
        }
        v.set(c"label", or(label, null(p)?)?)?;
        event(p, "session_renamed", title(v)?)?;
        let e = fields(
            p,
            &[
                ("type", text(p, "session_updated")?),
                ("sessionId", v.get(c"id")?),
                ("label", or(v.get(c"label")?, null(p)?)?),
            ],
        )?;
        broadcast(p, false, e)?;
        broadcast(p, true, e)?;
    }
    if !b.get(c"model")?.undefined()? {
        let model = trim(b.get(c"model")?)?;
        if model.truthy()? && !matches(model, r"^[A-Za-z0-9._:/\[\]-]{1,100}$")? {
            return invalid(p, "invalid model");
        }
        v.set(c"model", or(model, null(p)?)?)?;
        if cli(v)?.is_string("claude")? && v.get(c"kind")?.is_string("chat")? {
            close(p)?;
        }
        event(
            p,
            "session_model_changed",
            arrow(p, or(v.get(c"model")?, text(p, "默认")?)?)?,
        )?;
    }
    for key in [c"claudeWorkflow", c"preferSubtasks"] {
        let value = b.get(key)?;
        if value.undefined()? {
            continue;
        }
        if key == c"claudeWorkflow" && !v.get(key)?.equals(value)? && cli(v)?.is_string("claude")? {
            close(p)?;
        }
        v.set(key, value)?;
    }
    if !b.get(c"effort")?.undefined()? {
        let legacy = b.get(c"effort")?.is_string("ultracode")?
            && port(p, c"nameOf", &[cli(v)?])?.is_string("claude")?;
        if legacy && b.get(c"claudeWorkflow")?.undefined()? {
            v.set(c"claudeWorkflow", flag(p, true)?)?;
        }
        let effort = policy(
            p,
            c"normalizeEffort",
            &[if legacy {
                native(p, c"cliLegacyClaudeEffort", &[v.get(c"model")?])?
            } else {
                b.get(c"effort")?
            }],
        )?;
        if effort.undefined()? {
            return invalid(p, "invalid effort");
        }
        if !policy(p, c"validEffortForCli", &[cli(v)?, effort])?.truthy()? {
            return invalid(p, "invalid reasoning level");
        }
        v.set(c"effort", or(effort, null(p)?)?)?;
        if cli(v)?.is_string("claude")? {
            close(p)?;
        }
        let effective = policy(p, c"effectiveSessionEffort", &[v])?;
        let label = if effective.truthy()? {
            effective
        } else {
            policy(p, c"effortLabel", &[v.get(c"effort")?])?
        };
        event(p, "session_effort_changed", arrow(p, label)?)?;
    }
    if !b.get(c"agent")?.undefined()? {
        let agent = policy(p, c"normalizeCliAgent", &[cli(v)?, b.get(c"agent")?])?;
        if agent.undefined()? {
            return invalid(
                p,
                "agent is only supported by Claude/OpenCode and must be a valid agent name",
            );
        }
        v.set(c"agent", agent)?;
        if cli(v)?.is_string("claude")? && v.get(c"kind")?.is_string("chat")? {
            close(p)?;
        }
        event(
            p,
            "session_agent_changed",
            arrow(p, or(agent, text(p, "默认 agent")?)?)?,
        )?;
    }
    if !b.get(c"rolePrompt")?.undefined()? {
        let raw = b.get(c"rolePrompt")?;
        let rp = if raw.nullish()? {
            text(p, "")?
        } else {
            string(raw)?
        };
        if length(rp)? > 40000 {
            return invalid(p, "rolePrompt too long (max 40000)");
        }
        v.set(c"rolePrompt", or(call(rp, c"trim", &[])?, null(p)?)?)?;
        if cli(v)?.is_string("claude")? && v.get(c"kind")?.is_string("chat")? {
            close(p)?;
        }
        event(
            p,
            "session_role_changed",
            if v.get(c"rolePrompt")?.truthy()? {
                title(v)?
            } else {
                cat(p, &[title(v)?, text(p, "（清除，继承目录）")?])?
            },
        )?;
    }
    if !b.get(c"memory")?.undefined()? {
        let normalized = port(p, c"normalizeMemory", &[b.get(c"memory")?])?;
        if normalized.get(c"error")?.truthy()? {
            return reject(p, fields(p, &[("error", normalized.get(c"error")?)])?);
        }
        v.set(c"memory", normalized.get(c"entries")?)?;
        event(
            p,
            "memory_updated",
            text(
                p,
                if v.get(c"memory")?.truthy()? {
                    "手动编辑会话记忆"
                } else {
                    "清空会话记忆"
                },
            )?,
        )?;
        broadcast(
            p,
            false,
            fields(
                p,
                &[
                    ("type", text(p, "memory")?),
                    ("sessionId", v.get(c"id")?),
                    ("memory", or(v.get(c"memory")?, array(p)?)?),
                ],
            )?,
        )?;
    }
    if !b.get(c"autoContinue")?.undefined()? {
        v.set(c"autoContinue", flag(p, true)?)?;
    }
    if !b.get(c"autoCommit")?.undefined()? {
        let enabled = b.get(c"autoCommit")?.truthy()?;
        v.set(c"autoCommit", flag(p, enabled)?)?;
        event(
            p,
            "session_autocommit_changed",
            arrow(
                p,
                text(
                    p,
                    if enabled {
                        "自动提交合并"
                    } else {
                        "关闭"
                    },
                )?,
            )?,
        )?;
    }
    if !b.get(c"cliAccounts")?.undefined()? {
        let prev_agy = v
            .get(c"cliAccounts")?
            .optional(c"agy")?
            .string()?
            .map(|val| val.to_string_lossy());
        let checked = port(
            p,
            c"mergeAccounts",
            &[
                v.get(c"cliAccounts")?,
                b.get(c"cliAccounts")?,
                p.get(c"accounts")?,
                // 账号存在性校验沿用调用方注入的 hasAgyAccount（与 JS 版
                // mergeCliAccountsPatch 的第 4 个参数同名）；未注入时回落到原生账号表。
                fields(
                    p,
                    &[("hasAgyAccount", deps(p)?.optional(c"hasAgyAccount")?)],
                )?,
            ],
        )?;
        if !checked.get(c"ok")?.truthy()? {
            return reject(p, fields(p, &[("error", checked.get(c"error")?)])?);
        }
        if checked.get(c"value")?.truthy()? {
            v.set(c"cliAccounts", checked.get(c"value")?)?;
        } else {
            v.delete(c"cliAccounts")?;
        }
        let next_agy = v
            .get(c"cliAccounts")?
            .optional(c"agy")?
            .string()?
            .map(|val| val.to_string_lossy());
        if prev_agy != next_agy {
            // Antigravity 原生会话记录存放在各自账号/远端主机的 HOME 下；切换账号后旧 ID
            // 必然在新目标上找不到（conversation "..." not found），必须清空以开启新会话。
            if eq(cli(v)?, "agy")? && v.get(c"cliSessionId")?.truthy()? {
                v.set(c"cliSessionId", null(p)?)?;
            }
            let agy_state = v.get(c"cliStates")?.optional(c"agy")?;
            if agy_state.truthy()? && agy_state.get(c"cliSessionId")?.truthy()? {
                agy_state.set(c"cliSessionId", null(p)?)?;
            }
        }
        event(
            p,
            "session_cli_account_changed",
            arrow(
                p,
                or(
                    join(keys(or(v.get(c"cliAccounts")?, obj(p)?)?)?, ", ")?,
                    text(p, "本机登录")?,
                )?,
            )?,
        )?;
    }
    if let Some(r) = provider::apply(p)? {
        return Ok(r);
    }
    if !b.get(c"subagent")?.undefined()? {
        let checked = native(
            p,
            c"sessionSubagentNormalize",
            &[fields(
                p,
                &[
                    ("cli", cli(v)?),
                    ("provider", v.get(c"provider")?),
                    ("subagent", b.get(c"subagent")?),
                    ("validProviderId", deps(p)?.get(c"validProviderId")?),
                    ("providers", deps(p)?.get(c"providers")?),
                ],
            )?],
        )?;
        if !checked.get(c"ok")?.truthy()? {
            return reject(p, fields(p, &[("error", checked.get(c"error")?)])?);
        }
        v.set(
            c"subagent",
            native(
                p,
                c"sessionSubagentWithSource",
                &[
                    checked.get(c"value")?,
                    v.get(c"subagent")?,
                    flag(p, b.get(c"subagentInherited")?.is_true()?)?,
                ],
            )?,
        )?;
        if cli(v)?.is_string("claude")? {
            close(p)?;
        }
        let sa = v.get(c"subagent")?;
        let name = if sa.truthy()? {
            let summary = call(
                deps(p)?.get(c"providerRouterRuntime")?,
                c"getProviderSummary",
                &[
                    text(p, if codex(v)? { "codex" } else { "claude" })?,
                    sa.get(c"providerId")?,
                ],
            )?;
            cat(
                p,
                &[
                    or(summary.optional(c"name")?, sa.get(c"providerId")?)?,
                    text(p, " / ")?,
                    sa.get(c"model")?,
                ],
            )?
        } else {
            text(p, "默认(随主)")?
        };
        event(
            p,
            "session_subagent_changed",
            cat(p, &[title(v)?, text(p, " 子任务 → ")?, name])?,
        )?;
    }
    if !p.get(c"previousSelectionKey")?.equals(port(
        p,
        c"selectionKey",
        &[v.get(c"providerSelection")?],
    )?)? {
        v.delete(c"autoProviderLastRoute")?;
    }
    dep(p, c"rememberActiveCliState", &[v])?;
    if !preview(p)? {
        call(p.get(c"mutation")?, c"commit", &[])?;
    }
    if p.get(c"routeMutation")?.truthy()? || p.get(c"cliAccountsMutation")?.truthy()? {
        let e = fields(
            p,
            &[
                ("type", text(p, "session_configuration_applied")?),
                ("sessionId", v.get(c"id")?),
            ],
        )?;
        broadcast(p, true, e)?;
        broadcast(p, false, e)?;
    }
    reply(
        p,
        200,
        copy(
            v,
            &[
                ("cliStates", dep(p, c"cliStateSummary", &[v])?),
                ("cliAvailability", dep(p, c"cliAvailabilitySummary", &[])?),
                ("pendingCliHandoff", dep(p, c"cliHandoffSummary", &[v])?),
                (
                    "subagent",
                    policy(p, c"serializeSubagent", &[v.get(c"subagent")?])?,
                ),
                (
                    "providerSelection",
                    port(p, c"selectionDto", &[v.get(c"providerSelection")?])?,
                ),
                ("effectiveModel", policy(p, c"effectiveSessionModel", &[v])?),
                (
                    "effectiveEffort",
                    policy(p, c"effectiveSessionEffort", &[v])?,
                ),
            ],
        )?,
    )?;
    undef(p)
}

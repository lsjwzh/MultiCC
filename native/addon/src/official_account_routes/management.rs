use super::*;

pub(super) fn activate<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let res = a[1];
    if !unified(p)? {
        return error(res, 409, "统一官方账号未启用", true);
    }
    let id = req_id(a[0])?;
    if !id.is_string("global")? {
        let account = by_id(rows(p)?, id)?;
        if account.nullish()? {
            return error(res, 404, "账号不存在", true);
        }
        if !account.get(c"loggedIn")?.truthy()? {
            return error(res, 409, "请先完成该账号的登录", true);
        }
    }
    let Some(provider) =
        p.catch(|| call(provider(p)?, c"selectOfficialAccount", &[family(p)?, id]))?
    else {
        return error(res, 500, "账号切换保存失败", true);
    };
    send(
        res,
        None,
        fields(
            p,
            &[
                ("ok", flag(p, true)?),
                ("activeAccountId", id),
                ("provider", provider),
            ],
        )?,
    )
}
pub(super) fn list_accounts<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let out = ok(p)?;
    out.set(c"activeAccountId", active(p)?)?;
    let cli = deps(p)?.get(c"cliLogin")?;
    out.set(
        c"cliLogin",
        if cli.truthy()? {
            call(cli, c"status", &[family(p)?])?
        } else {
            null(p)?
        },
    )?;
    let list = array(p)?;
    if unified(p)? {
        push(
            list,
            fields(
                p,
                &[
                    ("id", text(p, "global")?),
                    ("label", text(p, "本机 CLI 登录账号")?),
                    ("global", flag(p, true)?),
                    ("active", flag(p, active(p)?.is_string("global")?)?),
                ],
            )?,
        )?;
    }
    let accounts = rows(p)?;
    for i in 0..length(accounts)? {
        let acct = accounts.element(i)?;
        let id = acct.get(c"id")?;
        let provider = if unified(p)? {
            call(
                provider(p)?,
                c"getProvider",
                &[family(p)?, provider_id(p, id)?],
            )?
        } else {
            lookup_provider(p, id)?
        };
        let row = copy(
            acct,
            &[
                ("active", flag(p, active(p)?.equals(id)?)?),
                (
                    "providerId",
                    if unified(p)? {
                        provider_id(p, id)?
                    } else if provider.truthy()? {
                        provider.get(c"id")?
                    } else {
                        null(p)?
                    },
                ),
                (
                    "providerName",
                    if provider.truthy()? {
                        provider.get(c"name")?
                    } else {
                        null(p)?
                    },
                ),
            ],
        )?;
        if codex(p)? {
            let f = deps(p)?.get(c"refresherStatus")?;
            row.set(
                c"refresh",
                if callable(f)? {
                    f.call_plain(&[id])?
                } else {
                    null(p)?
                },
            )?;
        } else {
            row.set(
                c"credential",
                call(deps(p)?.get(c"credentials")?, c"status", &[id])?,
            )?;
        }
        row.set(c"login", login::status(p, id)?)?;
        push(list, row)?;
    }
    out.set(c"accounts", list)?;
    send(a[1], None, out)
}
fn drop_account<'a>(p: L<'a>, id: L<'a>) -> Result<L<'a>> {
    call(
        accounts(p)?,
        if codex(p)? {
            c"deleteCodexAccount"
        } else {
            c"deleteClaudeAccount"
        },
        &[id],
    )
}
pub(super) fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(p, || {
        let body = a[0].get(c"body")?;
        let value = body.optional(c"label")?;
        let cleaned = replace(
            string(coalesce(value, text(p, "")?)?)?,
            if codex(p)? {
                r"[\u0000-\u001f\u007f]"
            } else {
                r"[ -\u007f]"
            },
            "g",
            "",
        )?;
        let label = slice(call(cleaned, c"trim", &[])?, 0., Some(64.))?;
        let binding = match call(root(p)?, c"parseBinding", &[body]) {
            Ok(v) => v,
            Err(e) => {
                return send(
                    a[1],
                    Some(400),
                    fields(
                        p,
                        &[
                            ("ok", flag(p, false)?),
                            ("error", caught_value(p, e)?.get(c"message")?),
                        ],
                    )?,
                )
            }
        };
        let acct = call(
            accounts(p)?,
            if codex(p)? {
                c"createCodexAccount"
            } else {
                c"createClaudeAccount"
            },
            &[fields(p, &[("label", label)])?],
        )?;
        let id = acct.get(c"id")?;
        let mut pid = null(p)?;
        let created = (|| -> Result<()> {
            pid = if unified(p)? {
                provider_id(p, id)?
            } else {
                let cfg = if codex(p)? {
                    fields(
                        p,
                        &[
                            ("auth", fields(p, &[("auth_mode", text(p, "chatgpt")?)])?),
                            ("config", text(p, "")?),
                        ],
                    )?
                } else {
                    fields(p, &[("env", obj(p)?)])?
                };
                cfg.set(c"officialAccount", fields(p, &[("id", id)])?)?;
                let name = cat(
                    p,
                    &[
                        text(
                            p,
                            if codex(p)? {
                                "Codex 官方 · "
                            } else {
                                "Claude 官方 · "
                            },
                        )?,
                        if label.truthy()? {
                            label
                        } else {
                            slice(id, 0., Some(6.))?
                        },
                    ],
                )?;
                call(
                    provider(p)?,
                    c"createProvider",
                    &[fields(
                        p,
                        &[
                            ("appType", family(p)?),
                            ("name", name),
                            ("settingsConfig", cfg),
                        ],
                    )?],
                )?
                .get(c"id")?
            };
            if binding.truthy()? {
                call(
                    provider(p)?,
                    c"updateProvider",
                    &[family(p)?, pid, fields(p, &[("egressBinding", binding)])?],
                )?;
            }
            Ok(())
        })();
        if let Err(err) = created {
            let message = caught_value(p, err)?.get(c"message")?;
            drop_account(p, id)?;
            if !unified(p)? && pid.truthy()? {
                p.catch(|| call(provider(p)?, c"deleteProvider", &[family(p)?, pid]))?;
            }
            return send(
                a[1],
                Some(500),
                fields(
                    p,
                    &[
                        ("ok", flag(p, false)?),
                        (
                            "error",
                            cat(p, &[text(p, "provider create failed: ")?, message])?,
                        ),
                    ],
                )?,
            );
        }
        login::respond(p, id, pid, a[1], true)
    })
}
pub(super) fn remove<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let id = req_id(a[0])?;
    if unified(p)? && id.is_string("global")? {
        return error(
            a[1],
            409,
            if codex(p)? {
                "“同 Codex 终端”为内置线路，不能删除"
            } else {
                "“同 Claude 终端”为内置线路，不能删除"
            },
            true,
        );
    }
    if unified(p)? && active(p)?.equals(id)? {
        call(
            provider(p)?,
            c"selectOfficialAccount",
            &[family(p)?, text(p, "global")?],
        )?;
    }
    let pending = p.get(c"pending")?;
    if pending.truthy()? && pending.get(c"id")?.equals(id)? {
        call(pending.get(c"listener")?, c"cancel", &[])?;
        p.set(c"pending", null(p)?)?;
    }
    delete(p.get(c"states")?, id)?;
    let record = if unified(p)? {
        null(p)?
    } else {
        lookup_provider(p, id)?
    };
    drop_account(p, id)?;
    let deleted = if record.truthy()? {
        let pid = record.get(c"id")?;
        call(provider(p)?, c"deleteProvider", &[family(p)?, pid])?;
        pid
    } else {
        null(p)?
    };
    send(
        a[1],
        None,
        fields(p, &[("ok", flag(p, true)?), ("deletedProviderId", deleted)])?,
    )
}

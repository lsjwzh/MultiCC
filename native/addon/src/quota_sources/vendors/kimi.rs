use super::*;
fn label(v: L<'_>) -> Result<L<'_>> {
    text(
        v,
        if strv(lower(empty(v)?)?)?.contains("kimi") {
            "Kimi"
        } else {
            "Moonshot"
        },
    )
}
fn host(v: L<'_>) -> Result<L<'_>> {
    let h = lower(empty(v)?)?;
    if strv(h)?.ends_with("moonshot.cn") {
        Ok(h)
    } else {
        text(v, "api.moonshot.cn")
    }
}
fn collect(p: L<'_>) -> Result<L<'_>> {
    let provider = ports(p)?.get(c"providers")?;
    let rows = p
        .catch(|| call(provider, c"listProviders", &[]))?
        .unwrap_or(array(p)?);
    let rows = or(rows, array(p)?)?;
    let out = array(p)?;
    let seen = set(p)?;
    rows.for_each(|s| {
        let target = p
            .catch(|| {
                call(
                    provider,
                    c"getProviderLimitTarget",
                    &[s.get(c"appType")?, s.get(c"id")?],
                )
            })?
            .unwrap_or(null(p)?);
        if !target.truthy()?
            || !target.get(c"strategy")?.is_string("kimi-balance")?
            || !target.get(c"apiKey")?.truthy()?
        {
            return Ok(());
        }
        let key = cat(
            p,
            &[
                target.get(c"host")?,
                text(p, ":")?,
                call(ports(p)?, c"keyHash", &[target.get(c"apiKey")?])?,
            ],
        )?;
        if !has(seen, key)? {
            call(seen, c"add", &[key])?;
            push(out, target)?;
        }
        Ok(())
    })?;
    Ok(out)
}
fn balance<'a>(v: L<'a>, target: L<'a>, ms: L<'a>, fetcher: L<'a>) -> Result<L<'a>> {
    let p = ctx(v, &[("target", target)])?;
    let ctrl = p.global()?.get(c"AbortController")?.construct(&[])?;
    p.set(c"ctrl", ctrl)?;
    timer(
        p,
        c"fetchTimer",
        ms,
        |p, _| call(p.get(c"ctrl")?, c"abort", &[]),
        false,
    )?;
    let url = cat(
        p,
        &[
            text(p, "https://")?,
            host(target.get(c"host")?)?,
            text(p, "/v1/users/me/balance")?,
        ],
    )?;
    let init = fields(
        p,
        &[
            ("method", text(p, "GET")?),
            (
                "headers",
                fields(
                    p,
                    &[(
                        "Authorization",
                        cat(p, &[text(p, "Bearer ")?, target.get(c"apiKey")?])?,
                    )],
                )?,
            ),
            ("signal", ctrl.get(c"signal")?),
        ],
    )?;
    let job = then(
        async_result(p, || fetcher.call_plain(&[url, init]))?,
        p,
        |p, a| {
            let res = a[0];
            if !res.truthy()? || !res.get(c"ok")?.truthy()? {
                let status = if res.truthy()? {
                    res.get(c"status")?
                } else {
                    null(p)?
                };
                let reason = if status.is_number(401.)? || status.is_number(403.)? {
                    "auth_rejected"
                } else if status.is_number(404.)? {
                    "endpoint_not_found"
                } else {
                    "http_error"
                };
                p.set(c"httpStatus", status)?;
                p.set(c"reason", text(p, reason)?)?;
                let job = recover(async_result(p, || call(res, c"text", &[]))?, p, |p, _| {
                    text(p, "")
                })?;
                return then(job, p, |p, a| {
                    let snippet = trim(replace(
                        slice(string(a[0])?, 0., Some(200.))?,
                        r"\s+",
                        "g",
                        " ",
                    )?)?;
                    fields(
                        p,
                        &[
                            ("error", flag(p, true)?),
                            ("httpStatus", p.get(c"httpStatus")?),
                            ("reason", p.get(c"reason")?),
                            (
                                "detail",
                                trim(cat(
                                    p,
                                    &[
                                        text(p, "HTTP ")?,
                                        p.get(c"httpStatus")?,
                                        text(p, " ")?,
                                        snippet,
                                    ],
                                )?)?,
                            ),
                        ],
                    )
                });
            }
            then(invoke(res, c"json", &[])?, p, |p, a| {
                let body = a[0];
                let data = if body.truthy()? && object(body)? {
                    body.get(c"data")?
                } else {
                    null(p)?
                };
                let failed = |reason: &str| {
                    fields(
                        p,
                        &[
                            ("error", flag(p, true)?),
                            ("httpStatus", num(p, 200.)?),
                            ("reason", text(p, reason)?),
                        ],
                    )
                };
                if !data.truthy()? || !object(data)? {
                    return failed("bad_shape");
                }
                let available = finite_number(data.get(c"available_balance")?)?;
                let voucher = finite_number(data.get(c"voucher_balance")?)?;
                let cash = finite_number(data.get(c"cash_balance")?)?;
                if available.nullish()? && voucher.nullish()? && cash.nullish()? {
                    return failed("no_balance_fields");
                }
                fields(
                    p,
                    &[
                        ("available", available),
                        ("voucher", voucher),
                        ("cash", cash),
                        ("currency", text(p, "CNY")?),
                    ],
                )
            })
        },
    )?;
    let job = recover(job, p, |p, a| {
        fields(
            p,
            &[
                ("error", flag(p, true)?),
                ("httpStatus", null(p)?),
                ("reason", text(p, "network_error")?),
                (
                    "detail",
                    call(
                        ports(p)?.get(c"upstreamError")?,
                        c"publicTransportError",
                        &[a[0]],
                    )?
                    .get(c"message")?,
                ),
            ],
        )
    })?;
    finally(job, p, |p, _| {
        clear_timer(p, c"fetchTimer")?;
        undef(p)
    })
}
fn site<'a>(p: L<'a>, target: L<'a>, poll: L<'a>) -> Result<L<'a>> {
    let state = ctx(p, &[("target", target)])?;
    let job = if callable(poll)? {
        async_result(state, || poll.call_plain(&[target]))?
    } else {
        balance(p, target, num(p, 6000.)?, ports(p)?.get(c"outboundFetch")?)?
    };
    let job = recover(job, state, |p, _| {
        fields(
            p,
            &[
                ("error", flag(p, true)?),
                ("httpStatus", null(p)?),
                ("reason", text(p, "network_error")?),
            ],
        )
    })?;
    then(job, state, |p, a| {
        let t = p.get(c"target")?;
        let b = a[0];
        let out = fields(
            p,
            &[("host", t.get(c"host")?), ("site", label(t.get(c"host")?)?)],
        )?;
        let ok = b.truthy()? && !b.get(c"error")?.truthy()?;
        out.set(c"ok", flag(p, ok)?)?;
        if ok {
            for k in [c"available", c"voucher", c"cash"] {
                out.set(k, b.get(k)?)?;
            }
            out.set(c"currency", or(b.get(c"currency")?, text(p, "CNY")?)?)?;
        } else {
            out.set(
                c"httpStatus",
                coalesce(b.optional(c"httpStatus")?, null(p)?)?,
            )?;
            out.set(
                c"reason",
                or(b.optional(c"reason")?, text(p, "fetch_failed")?)?,
            )?;
        }
        Ok(out)
    })
}
fn usage<'a>(v: L<'a>, prefer: L<'a>, at: L<'a>, deps: L<'a>) -> Result<L<'a>> {
    let deps = default_object(deps)?;
    let p = ctx(v, &[("vendor", v), ("deps", deps), ("at", at)])?;
    let targets = deps.get(c"targets")?;
    let targets = if targets.is_array()? {
        targets
    } else {
        collect(v)?
    };
    if length(targets)? == 0 {
        return resolved(status(p, "not_configured", "no kimi provider configured")?);
    }
    let wanted = trim(lower(empty(prefer)?)?)?;
    let ordered = array(p)?;
    if wanted.truthy()? {
        for matching in [true, false] {
            targets.for_each(|t| {
                if t.get(c"host")?.equals(wanted)? == matching {
                    push(ordered, t)?
                }
                Ok(())
            })?;
        }
    } else {
        targets.for_each(|t| push(ordered, t))?;
    }
    let jobs = array(p)?;
    ordered.for_each(|t| push(jobs, site(p, t, deps.get(c"poll")?)?))?;
    then(all(jobs)?, p, |p, a| {
        let sites = a[0];
        p.set(c"sites", sites)?;
        let mut ok = false;
        let mut auth = true;
        sites.for_each(|s| {
            ok |= s.get(c"ok")?.truthy()?;
            auth &= s.get(c"reason")?.is_string("auth_rejected")?;
            Ok(())
        })?;
        if ok {
            return fields(
                p,
                &[
                    ("status", text(p, "ok")?),
                    ("fetchedAt", p.get(c"at")?),
                    ("sites", sites),
                ],
            );
        }
        let c = p.get(c"deps")?.get(c"console")?;
        if auth && (c.undefined()? || callable(c)?) {
            let job = if c.undefined()? {
                pages::subscription(p.get(c"vendor")?, undef(p)?)?
            } else {
                async_result(p, || c.call_plain(&[]))?
            };
            let job = recover(job, p, |p, a| failure(p, "unavailable", a[0], ""))?;
            return then(job, p, |p, a| {
                let r = a[0];
                let status_ = r.optional(c"status")?;
                if status_.is_string("ok")? {
                    return copy(r, &[("sites", p.get(c"sites")?)]);
                }
                if status_.is_string("needs_login")? {
                    return fields(
                        p,
                        &[
                            ("status", text(p, "needs_login")?),
                            ("error", r.get(c"error")?),
                            ("loginUrl", p.get(c"vendor")?.get(c"url")?),
                            ("sites", p.get(c"sites")?),
                        ],
                    );
                }
                fields(
                    p,
                    &[
                        ("status", text(p, "unavailable")?),
                        (
                            "error",
                            cat(
                                p,
                                &[
                                    text(
                                        p,
                                        "余额 API 全部 401（疑似订阅 key），订阅页抓取也失败：",
                                    )?,
                                    or(r.optional(c"error")?, text(p, "unknown")?)?,
                                ],
                            )?,
                        ),
                        ("fetchedAt", p.get(c"at")?),
                        ("sites", p.get(c"sites")?),
                    ],
                )
            });
        }
        fields(
            p,
            &[
                ("status", text(p, "unavailable")?),
                ("error", text(p, "all kimi fetches failed")?),
                ("fetchedAt", p.get(c"at")?),
                ("sites", sites),
            ],
        )
    })
}
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    let api = defaulted_methods(
        p,
        &[
            ("fetchKimiUsage", 1, 3, |p, a| {
                async_result(p, || {
                    usage(p, a[0], with_default(a[1], date_now(p)?)?, a[2])
                })
            }),
            ("fetchKimiBalance", 1, 3, |p, a| {
                async_result(p, || {
                    balance(
                        p,
                        a[0],
                        with_default(a[1], num(p, 6000.)?)?,
                        with_default(a[2], ports(p)?.get(c"outboundFetch")?)?,
                    )
                })
            }),
            ("fetchKimiSubscriptionPage", 0, 1, |p, a| {
                async_result(p, || pages::subscription(p, a[0]))
            }),
            ("summarizeSubscriptionText", 1, 2, |p, a| {
                parse::summary(a[0], with_default(a[1], date_now(p)?)?, "kimi")
            }),
            ("subscriptionPanelReady", 1, 1, |_, a| {
                parse::ready(a[0], "kimi")
            }),
            ("windowTokenForLabel", 1, 1, |_, a| {
                parse::window(a[0], false)
            }),
            ("parseResetAfter", 1, 2, |p, a| {
                parse::reset(a[0], with_default(a[1], date_now(p)?)?, false)
            }),
            ("collectKimiTargets", 0, 0, |p, _| collect(p)),
            ("siteLabel", 1, 1, |_, a| label(a[0])),
            ("balanceHost", 1, 1, |_, a| host(a[0])),
            ("rememberKimiBalance", 1, 1, |p, a| {
                let result = a[0];
                let sites = result.optional(c"sites")?;
                let mut balance = false;
                if result.optional(c"status")?.is_string("ok")? && sites.is_array()? {
                    sites.for_each(|s| {
                        if s.truthy()? && s.get(c"ok")?.truthy()? && finite(s.get(c"available")?)? {
                            balance = true;
                        }
                        Ok(())
                    })?;
                }
                if balance {
                    p.set(c"lastBalance", result)?;
                }
                with_default(p.get(c"lastBalance")?, null(p)?)
            }),
            ("lastKimiBalance", 0, 0, |p, _| {
                with_default(p.get(c"lastBalance")?, null(p)?)
            }),
        ],
    )?;
    api.set(c"KIMI_SUBSCRIPTION_URL", p.get(c"url")?)?;
    Ok(api)
}

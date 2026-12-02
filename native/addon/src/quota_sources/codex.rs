use super::*;
fn attempt(p: L<'_>) -> Result<L<'_>> {
    let opts = p.get(c"options")?;
    let auth = call(ports(p)?, c"readCodexAuth", &[opts.get(c"authFile")?])?;
    if !auth.truthy()? {
        return resolved(status(
            p,
            "no_auth",
            if opts.get(c"authFile")?.truthy()? {
                "该账号尚未完成登录"
            } else {
                "未找到 ~/.codex/auth.json，请先登录 codex"
            },
        )?);
    }
    let ctrl = p.global()?.get(c"AbortController")?.construct(&[])?;
    p.set(c"ctrl", ctrl)?;
    timer(
        p,
        c"fetchTimer",
        num(p, 10000.)?,
        |p, _| call(p.get(c"ctrl")?, c"abort", &[]),
        false,
    )?;
    let job = async_result(p, || {
        call(
            ports(p)?,
            c"requestCodexUsage",
            &[
                auth,
                fields(
                    p,
                    &[
                        ("fetch", opts.get(c"fetch")?),
                        ("signal", ctrl.get(c"signal")?),
                    ],
                )?,
            ],
        )
    })?;
    let job = then(job, p, |p, a| {
        let res = a[0];
        p.set(c"response", res)?;
        let code = res.get(c"status")?.number()?;
        if code == 401. || code == 403. {
            let j = recover(invoke(res, c"json", &[])?, p, |p, _| obj(p))?;
            return then(j, p, |p, a| {
                let code = or(a[0].optional(c"error")?.optional(c"code")?, text(p, "")?)?;
                let tail = if code.truthy()? {
                    format!(" {}", strv(code)?)
                } else {
                    String::new()
                };
                let out = status(
                    p,
                    "no_auth",
                    &format!(
                        "Codex 登录凭证已失效（HTTP {}{}），请重新登录 codex",
                        strv(p.get(c"response")?.get(c"status")?)?,
                        tail
                    ),
                )?;
                out.set(c"authRejected", flag(p, true)?)?;
                Ok(out)
            });
        }
        if !res.get(c"ok")?.truthy()? {
            return status(
                p,
                "unavailable",
                &format!("HTTP {}", strv(res.get(c"status")?)?),
            );
        }
        then(invoke(res, c"json", &[])?, p, |p, a| {
            fields(p, &[("body", a[0])])
        })
    })?;
    let job = recover(job, p, |p, a| {
        if p.get(c"ctrl")?.get(c"signal")?.get(c"aborted")?.truthy()? {
            status(p, "unavailable", "timeout after 10000ms")
        } else {
            failure(p, "unavailable", a[0], "fetch failed")
        }
    })?;
    finally(job, p, |p, _| {
        clear_timer(p, c"fetchTimer")?;
        undef(p)
    })
}
fn reset<'a>(w: L<'a>, at: L<'a>) -> Result<L<'a>> {
    let n = finite_number(w.get(c"reset_at")?)?;
    if !n.nullish()? {
        return Ok(n);
    }
    let after = finite_number(w.get(c"reset_after_seconds")?)?;
    if after.nullish()? {
        null(w)
    } else {
        num(w, (at.number()? / 1000.).trunc() + after.number()?)
    }
}
fn finish<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let outcome = a[0];
    if outcome.get(c"status")?.truthy()? {
        return pick(outcome, &[c"status", c"error"]);
    }
    let body = outcome.get(c"body")?;
    let rl = if body.truthy()? && object(body)? {
        body.get(c"rate_limit")?
    } else {
        null(p)?
    };
    if !rl.truthy()? || !object(rl)? {
        return status(p, "unavailable", "rate_limit missing");
    }
    let at = p.get(c"at")?;
    let parsed = call(
        ports(p)?.get(c"native")?,
        c"limitCacheRecorderRequestValue",
        &[
            text(p, "codexRateLimitWindows")?,
            fields(p, &[("body", rl), ("now", at)])?,
        ],
    )?;
    let windows = array(p)?;
    let mut weekly = null(p)?;
    parsed.for_each(|w| {
        let row = fields(
            p,
            &[
                ("window", w.get(c"window")?),
                ("usedPercent", w.get(c"usedPercent")?),
                (
                    "remainingPercent",
                    num(p, (100. - w.get(c"usedPercent")?.number()?).max(0.))?,
                ),
                ("windowSeconds", w.get(c"windowSeconds")?),
                ("resetsAt", w.get(c"resetsAt")?),
            ],
        )?;
        if weekly.nullish()? && row.get(c"window")?.is_string("1wk")? {
            weekly = pick(
                row,
                &[
                    c"usedPercent",
                    c"remainingPercent",
                    c"windowSeconds",
                    c"resetsAt",
                ],
            )?;
        }
        push(windows, row)
    })?;
    if length(windows)? == 0 {
        return status(p, "unavailable", "no rate-limit window exposed");
    }
    let additional = array(p)?;
    let raw = body.get(c"additional_rate_limits")?;
    if raw.is_array()? {
        raw.for_each(|a| {
            let w = a.optional(c"rate_limit")?.optional(c"primary_window")?;
            if a.truthy()? && a.get(c"limit_name")?.truthy()? && w.truthy()? {
                push(
                    additional,
                    fields(
                        p,
                        &[
                            ("name", a.get(c"limit_name")?),
                            (
                                "usedPercent",
                                coalesce(finite_number(w.get(c"used_percent")?)?, num(p, 0.)?)?,
                            ),
                            ("resetsAt", reset(w, at)?),
                        ],
                    )?,
                )?;
            }
            Ok(())
        })?;
    }
    let credits = body.get(c"credits")?;
    let credits = if credits.truthy()? && object(credits)? {
        fields(
            p,
            &[
                (
                    "hasCredits",
                    flag(p, credits.get(c"has_credits")?.is_true()?)?,
                ),
                (
                    "balance",
                    coalesce(credits.get(c"balance")?, text(p, "0")?)?,
                ),
            ],
        )?
    } else {
        null(p)?
    };
    let out = fields(
        p,
        &[
            ("status", text(p, "ok")?),
            ("fetchedAt", at),
            // Reserve the legacy wire positions before filling metadata below.
            ("planType", null(p)?),
            ("email", null(p)?),
            (
                "limitReached",
                flag(p, rl.get(c"limit_reached")?.is_true()?)?,
            ),
            ("windows", windows),
            ("weekly", weekly),
            ("additional", additional),
            ("credits", credits),
        ],
    )?;
    for (wire, key) in [(c"plan_type", c"planType"), (c"email", c"email")] {
        let v = body.get(wire)?;
        out.set(
            key,
            if v.kind()? == sys::ValueType::napi_string {
                v
            } else {
                null(p)?
            },
        )?;
    }
    Ok(out)
}
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    defaulted_methods(
        p,
        &[("fetchCodexUsage", 0, 2, |p, a| {
            let p = ctx(
                p,
                &[
                    ("at", with_default(a[0], date_now(p)?)?),
                    ("options", default_object(a[1])?),
                ],
            )?;
            async_result(p, || {
                let options = p.get(c"options")?;
                let configured = options.get(c"refreshAuth")?;
                p.set(
                    c"refreshAuth",
                    if callable(configured)? {
                        options.get(c"refreshAuth")?
                    } else {
                        ports(p)?.get(c"refreshCodexAuth")?
                    },
                )?;
                then(attempt(p)?, p, |p, a| {
                    if !a[0].get(c"authRejected")?.truthy()? {
                        return finish(p, a);
                    }
                    p.set(c"outcome", a[0])?;
                    let options = p.get(c"options")?;
                    let f = p.get(c"refreshAuth")?;
                    then(
                        f.call_plain(&[fields(
                            p,
                            &[("authFile", or(options.get(c"authFile")?, null(p)?)?)],
                        )?])?,
                        p,
                        |p, a| {
                            if a[0].truthy()? {
                                then(attempt(p)?, p, finish)
                            } else {
                                finish(p, &mut [p.get(c"outcome")?])
                            }
                        },
                    )
                })
            })
        })],
    )
}

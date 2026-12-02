use super::*;
fn cookie_file(p: L<'_>) -> Result<L<'_>> {
    path_join(p, &[data_dir(p)?, text(p, "qoder-cookies.json")?])
}
fn load(p: L<'_>) -> Result<L<'_>> {
    let v = super::super::read_json(p, cookie_file(p)?, false)?;
    if v.truthy()?
        && v.optional(c"cookies")?.is_array()?
        && v.get(c"savedAt")?.truthy()?
        && date_now(p)?.number()? - v.get(c"savedAt")?.number()? < 604800000.
    {
        Ok(v)
    } else {
        null(p)
    }
}
fn save<'a>(p: L<'a>, cookies: L<'a>) -> Result<L<'a>> {
    let s = ctx(p, &[("cookies", cookies)])?;
    let job = then(
        invoke(
            ports(p)?.get(c"fsAsync")?,
            c"mkdir",
            &[data_dir(p)?, fields(p, &[("recursive", flag(p, true)?)])?],
        )?,
        s,
        |p, _| {
            let body = fields(
                p,
                &[("savedAt", date_now(p)?), ("cookies", p.get(c"cookies")?)],
            )?;
            let raw = call(
                p.global()?.get(c"JSON")?,
                c"stringify",
                &[body, null(p)?, num(p, 2.)?],
            )?;
            call(
                ports(p)?.get(c"fsAsync")?,
                c"writeFile",
                &[cookie_file(p)?, raw],
            )
        },
    )?;
    recover(job, s, |p, _| undef(p))
}
fn header(cookies: L<'_>) -> Result<L<'_>> {
    let out = array(cookies)?;
    or(cookies, array(cookies)?)?.for_each(|c| {
        if c.truthy()? && c.get(c"name")?.truthy()? {
            push(
                out,
                cat(c, &[c.get(c"name")?, text(c, "=")?, c.get(c"value")?])?,
            )?;
        }
        Ok(())
    })?;
    join(out, "; ")
}
fn looks(v: L<'_>) -> Result<bool> {
    Ok(v.truthy()?
        && object(v)?
        && (v.get(c"total_quota")?.truthy()?
            || v.get(c"plan_quota")?.truthy()?
            || v.get(c"resource_package_quota")?.truthy()?))
}
fn unauth(v: L<'_>) -> Result<bool> {
    let st = v.get(c"statusCode")?.number()?;
    Ok(st == 401.
        || st == 403.
        || (st >= 300.
            && st < 400.
            && call(
                regex(v, "sign-?in|login", "i")?,
                c"test",
                &[or(v.get(c"location")?, text(v, "")?)?],
            )?
            .truthy()?))
}
fn request<'a>(v: L<'a>, url: &str, jar: L<'a>, f: L<'a>) -> Result<L<'a>> {
    let p = ctx(v, &[])?;
    let ctrl = p.global()?.get(c"AbortController")?.construct(&[])?;
    p.set(c"ctrl", ctrl)?;
    timer(
        p,
        c"fetchTimer",
        v.get(c"httpTimeout")?,
        |p, _| call(p.get(c"ctrl")?, c"abort", &[]),
        false,
    )?;
    let init = fields(
        p,
        &[
            ("method", text(p, "GET")?),
            ("redirect", text(p, "manual")?),
            (
                "headers",
                fields(
                    p,
                    &[
                        ("Cookie", jar),
                        ("Accept", text(p, "application/json")?),
                        ("x-requested-with", text(p, "XMLHttpRequest")?),
                    ],
                )?,
            ),
            ("signal", ctrl.get(c"signal")?),
        ],
    )?;
    let job = then(
        async_result(p, || f.call_plain(&[text(p, url)?, init]))?,
        p,
        |p, a| {
            let res = a[0];
            p.set(c"response", res)?;
            let job = recover(invoke(res, c"json", &[])?, p, |p, a| {
                if p.get(c"ctrl")?.get(c"signal")?.get(c"aborted")?.truthy()? {
                    Err(a[0].throw_error())
                } else {
                    null(p)
                }
            })?;
            then(job, p, |p, a| {
                let res = p.get(c"response")?;
                fields(
                    p,
                    &[
                        ("statusCode", res.get(c"status")?),
                        (
                            "location",
                            or(
                                call(res.get(c"headers")?, c"get", &[text(p, "location")?])?,
                                text(p, "")?,
                            )?,
                        ),
                        ("json", a[0]),
                    ],
                )
            })
        },
    )?;
    let job = recover(job, p, |p, a| {
        if p.get(c"ctrl")?.get(c"signal")?.get(c"aborted")?.truthy()? {
            let e = p.global()?.get(c"Error")?.construct(&[
                text(p, "qoder API timeout")?,
                fields(p, &[("cause", a[0])])?,
            ])?;
            Err(e.throw_error())
        } else {
            Err(a[0].throw_error())
        }
    })?;
    finally(job, p, |p, _| {
        clear_timer(p, c"fetchTimer")?;
        undef(p)
    })
}
fn cookies<'a>(v: L<'a>, cookies: L<'a>, fetcher: L<'a>) -> Result<L<'a>> {
    let jar = header(cookies)?;
    if !jar.truthy()? {
        return resolved(status(v, "needs_login", "没有 qoder.com.cn 的会话 cookie")?);
    }
    let p = ctx(v, &[("vendor", v), ("jar", jar), ("fetch", fetcher)])?;
    then(
        request(
            v,
            "https://qoder.com.cn/api/v2/me/usages/big_model_credits",
            jar,
            fetcher,
        )?,
        p,
        |p, a| {
            let r = a[0];
            if unauth(r)? {
                return status(p, "needs_login", "qoder.com.cn 会话已失效");
            }
            if !r.get(c"statusCode")?.is_number(200.)? || !looks(r.get(c"json")?)? {
                return status(
                    p,
                    "unavailable",
                    &format!("用量 API 返回 HTTP {}", strv(r.get(c"statusCode")?)?),
                );
            }
            p.set(c"quota", r.get(c"json")?)?;
            let job = then(
                request(
                    p.get(c"vendor")?,
                    "https://qoder.com.cn/api/v1/me/userplan",
                    p.get(c"jar")?,
                    p.get(c"fetch")?,
                )?,
                p,
                |p, a| {
                    if a[0].get(c"statusCode")?.is_number(200.)? && a[0].get(c"json")?.truthy()? {
                        a[0].get(c"json")
                    } else {
                        null(p)
                    }
                },
            )?;
            then(recover(job, p, |p, _| null(p))?, p, |p, a| {
                fields(
                    p,
                    &[
                        ("status", text(p, "ok")?),
                        ("fetchedAt", date_now(p)?),
                        ("quota", p.get(c"quota")?),
                        ("plan", a[0]),
                    ],
                )
            })
        },
    )
}
fn page_read<'a>(v: L<'a>, page: L<'a>) -> Result<L<'a>> {
    let p = ctx(v, &[("vendor", v), ("page", page)])?;
    let job = then(
        invoke(page, c"enable", &[strings(p, &["Network", "Page"])?])?,
        p,
        |p, _| {
            call(
                p.get(c"page")?,
                c"navigate",
                &[p.get(c"vendor")?.get(c"url")?],
            )
        },
    )?;
    let job = then(job, p, |p, _| {
        let predicate = function(p, "qoderResponse", 0, 0, |p, _| {
            then(
                call(p.get(c"page")?, c"evaluate", &[text(p, "location.href")?])?,
                p,
                |p, a| {
                    if a[0].kind()? == sys::ValueType::napi_string
                        && call(regex(p, "sign-?in|login", "i")?, c"test", &[a[0]])?.truthy()?
                    {
                        p.set(c"needsLogin", flag(p, true)?)?;
                        return flag(p, true);
                    }
                    let predicate = function(p, "quotaResponse", 1, 1, |p, a| {
                        let u = a[0].get(c"url")?;
                        flag(
                            p,
                            contains(u, text(p, "usages/big_model_credits")?)?
                                && !contains(u, text(p, "histories")?)?,
                        )
                    })?;
                    call(p.get(c"page")?, c"findResponse", &[predicate])
                },
            )
        })?;
        call(
            p.get(c"page")?,
            c"waitFor",
            &[
                predicate,
                fields(p, &[("timeoutMs", p.get(c"vendor")?.get(c"timeout")?)])?,
            ],
        )
    })?;
    then(job, p, |p, a| {
        if p.get(c"needsLogin")?.truthy()? {
            return status(p, "needs_login", "请在 Chrome 中登录 qoder.com.cn");
        }
        if !a[0].truthy()? {
            return status(p, "unavailable", "未能捕获用量 API 响应");
        }
        let job = then(
            invoke(p.get(c"page")?, c"responseBody", &[a[0].get(c"requestId")?])?,
            p,
            |_, a| parse(a[0]),
        )?;
        then(recover(job, p, |p, _| null(p))?, p, |p, a| {
            if !looks(a[0])? {
                return status(p, "unavailable", "用量 API 响应无法解析");
            }
            p.set(c"quota", a[0])?;
            let predicate = function(p, "planResponse", 1, 1, |p, a| {
                flag(p, contains(a[0].get(c"url")?, text(p, "userplan")?)?)
            })?;
            let hit = call(p.get(c"page")?, c"findResponse", &[predicate])?;
            let job = if hit.truthy()? {
                let job = then(
                    invoke(p.get(c"page")?, c"responseBody", &[hit.get(c"requestId")?])?,
                    p,
                    |_, a| parse(a[0]),
                )?;
                recover(job, p, |p, _| null(p))?
            } else {
                resolved(null(p)?)?
            };
            then(job, p, |p, a| {
                fields(
                    p,
                    &[
                        ("status", text(p, "ok")?),
                        ("fetchedAt", date_now(p)?),
                        ("quota", p.get(c"quota")?),
                        ("plan", a[0]),
                    ],
                )
            })
        })
    })
}
pub(super) fn browser(p: L<'_>) -> Result<L<'_>> {
    let v = p.get(c"vendor")?;
    let b = p.get(c"browser")?;
    let job = then(
        invoke(
            p.get(c"browserOwner")?,
            c"getCookies",
            &[text(p, "qoder.com.cn")?, fields(p, &[("browser", b)])?],
        )?,
        p,
        |p, a| {
            let c = a[0];
            p.set(c"cookies", c)?;
            if length(c)? == 0 {
                p.set(
                    c"lastNeedsLogin",
                    status(
                        p,
                        "needs_login",
                        "浏览器中没有 qoder.com.cn 的登录态，点余量徽标可打开登录窗口",
                    )?,
                )?;
                return fields(p, &[("next", flag(p, true)?)]);
            }
            let v = p.get(c"vendor")?;
            then(
                cookies(v, c, ports(p)?.get(c"outboundFetch")?)?,
                p,
                |p, a| {
                    let r = a[0];
                    let st = r.get(c"status")?;
                    if st.is_string("ok")? {
                        let out = copy(
                            r,
                            &[("source", cat(p, &[p.get(c"label")?, text(p, "-cookies")?])?)],
                        )?;
                        return then(save(p, p.get(c"cookies")?)?, out, constant);
                    }
                    if st.is_string("needs_login")? {
                        p.set(c"lastNeedsLogin", r)?;
                        return fields(p, &[("next", flag(p, true)?)]);
                    }
                    let v = p.get(c"vendor")?;
                    let fn_ = function(v, "qoderPage", 1, 1, |v, a| page_read(v, a[0]))?;
                    then(
                        call(
                            v.get(c"chrome")?,
                            c"withPage",
                            &[fn_, fields(p, &[("browser", p.get(c"browser")?)])?],
                        )?,
                        p,
                        |p, a| {
                            if a[0].get(c"status")?.is_string("ok")? {
                                let out = copy(
                                    a[0],
                                    &[("source", cat(p, &[p.get(c"label")?, text(p, "-page")?])?)],
                                )?;
                                then(save(p, p.get(c"cookies")?)?, out, constant)
                            } else {
                                Ok(a[0])
                            }
                        },
                    )
                },
            )
        },
    )?;
    let job = recover(job, p, |p, a| failure(p, "unavailable", a[0], ""))?;
    let job = finally(job, p, close_browser)?;
    let _ = v;
    then(job, p, |p, a| {
        if a[0].get(c"next")?.truthy()? {
            browser_next(p, &mut [])
        } else {
            Ok(a[0])
        }
    })
}
fn usage(v: L<'_>) -> Result<L<'_>> {
    let saved = load(v)?;
    if !saved.truthy()? {
        return browser_sources(v);
    }
    let job = then(
        cookies(v, saved.get(c"cookies")?, ports(v)?.get(c"outboundFetch")?)?,
        v,
        |p, a| {
            if a[0].get(c"status")?.is_string("ok")? {
                copy(a[0], &[("source", text(p, "saved-cookies")?)])
            } else {
                null(p)
            }
        },
    )?;
    then(recover(job, v, |p, _| null(p))?, v, |p, a| {
        if a[0].truthy()? {
            Ok(a[0])
        } else {
            browser_sources(p)
        }
    })
}
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    p.set(
        c"httpTimeout",
        env_number(p, c"QODER_QUOTA_HTTP_TIMEOUT_MS", 8000.)?,
    )?;
    let api = defaulted_methods(
        p,
        &[
            ("fetchQoderUsage", 0, 0, |p, _| async_result(p, || usage(p))),
            ("fetchWithCookies", 1, 2, |p, a| {
                async_result(p, || {
                    cookies(
                        p,
                        a[0],
                        with_default(a[1], ports(p)?.get(c"outboundFetch")?)?,
                    )
                })
            }),
            ("loadSavedCookies", 0, 0, |p, _| load(p)),
            ("cookieHeader", 1, 1, |_, a| header(a[0])),
            ("looksLikeQuota", 1, 1, |p, a| flag(p, looks(a[0])?)),
            ("isUnauthenticated", 1, 1, |p, a| flag(p, unauth(a[0])?)),
        ],
    )?;
    api.set(c"LOGIN_PAGE_URL", text(p, "https://qoder.com.cn/account")?)?;
    Ok(api)
}

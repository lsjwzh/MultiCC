use super::*;
const API_SCRIPT: &str = r#"(async () => {
  try {
    const orgs = await fetch('/api/organizations', { headers: { accept: 'application/json' } });
    if (!orgs.ok) return { error: 'orgs_http_' + orgs.status };
    const list = await orgs.json();
    const org = Array.isArray(list) ? list.find((o) => o && o.uuid) : null;
    if (!org) return { error: 'no_org' };
    const usage = await fetch('/api/organizations/' + org.uuid + '/usage', { headers: { accept: 'application/json' } });
    if (!usage.ok) return { error: 'usage_http_' + usage.status };
    return { usage: await usage.json() };
  } catch (err) { return { error: String((err && err.message) || err) }; }
})()"#;
pub(super) fn claude_api<'a>(v: L<'a>, page: L<'a>) -> Result<L<'a>> {
    let p = ctx(v, &[("vendor", v), ("page", page)])?;
    let job = recover(
        invoke(
            page,
            c"evaluate",
            &[
                text(p, API_SCRIPT)?,
                fields(p, &[("awaitPromise", flag(p, true)?)])?,
            ],
        )?,
        p,
        |p, _| null(p),
    )?;
    then(job, p, |p, a| {
        let body = a[0];
        if !body.truthy()? || body.get(c"error")?.truthy()? || !body.get(c"usage")?.truthy()? {
            return null(p);
        }
        let summary = parse::oauth(body.get(c"usage")?)?;
        if !summary.truthy()? {
            return null(p);
        }
        let out = result(
            p,
            "usage-api",
            p.get(c"vendor")?.get(c"url")?,
            summary,
            undef(p)?,
        )?;
        out.set(c"usage", body.get(c"usage")?)?;
        Ok(out)
    })
}
fn panel<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let v = p.get(c"vendor")?;
    let k = kind(v)?;
    let timeout = env_number(
        p,
        match k.as_str() {
            "claude" => c"CLAUDE_QUOTA_PANEL_TIMEOUT_MS",
            "aliyun" => c"ALIYUN_QUOTA_PANEL_TIMEOUT_MS",
            _ => c"KIMI_QUOTA_PANEL_TIMEOUT_MS",
        },
        30000.,
    )?;
    let predicate = function(p, "panelReady", 0, 0, |p, _| {
        then(
            call(
                p.get(c"page")?,
                c"evaluate",
                &[text(p, "document.body ? document.body.innerText : \"\"")?],
            )?,
            p,
            |p, a| {
                if a[0].kind()? == sys::ValueType::napi_string
                    && parse::ready(a[0], &kind(p.get(c"vendor")?)?)?.truthy()?
                {
                    Ok(a[0])
                } else {
                    null(p)
                }
            },
        )
    })?;
    then(
        call(
            p.get(c"page")?,
            c"waitFor",
            &[
                predicate,
                fields(p, &[("timeoutMs", timeout), ("intervalMs", num(p, 800.)?)])?,
            ],
        )?,
        p,
        |p, a| {
            let t = or(a[0], text(p, "")?)?;
            let v = p.get(c"vendor")?;
            let k = kind(v)?;
            if !trim(t)?.truthy()? {
                return status(
                    p,
                    "unavailable",
                    match k.as_str() {
                        "claude" => "用量面板未渲染（可能被 Cloudflare 拦截或页面改版）",
                        "aliyun" => "控制台未渲染出用量面板（可能未登录、无套餐或页面改版）",
                        _ => "订阅页未渲染出用量面板（可能未登录或页面改版）",
                    },
                );
            }
            let summary = parse::summary(t, date_now(p)?, &k)?;
            result(
                p,
                match k.as_str() {
                    "claude" => "usage-page",
                    "aliyun" => "console-page",
                    _ => "subscription-page",
                },
                p.get(c"settled")?,
                summary,
                t,
            )
        },
    )
}
pub(super) fn read<'a>(v: L<'a>, page: L<'a>) -> Result<L<'a>> {
    if kind(v)? == "opencode" {
        return opencode::page(v, page);
    }
    let p = ctx(v, &[("vendor", v), ("page", page)])?;
    let claude = kind(v)? == "claude";
    let job = then(
        invoke(
            page,
            c"enable",
            &[strings(
                p,
                if claude {
                    &["Runtime", "Page"]
                } else {
                    &["Network", "Page"]
                },
            )?],
        )?,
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
        let v = p.get(c"vendor")?;
        let k = kind(v)?;
        let predicate = function(p, "pageSettled", 0, 0, |p, _| {
            then(
                call(p.get(c"page")?, c"evaluate", &[text(p, "location.href")?])?,
                p,
                |p, a| {
                    let href = a[0];
                    if href.kind()? != sys::ValueType::napi_string || !href.truthy()? {
                        return null(p);
                    }
                    let k = kind(p.get(c"vendor")?)?;
                    let pattern = match k.as_str() {
                        "claude" => r"/login|sign-?in|auth\.claude\.ai",
                        "aliyun" => r"signin\.aliyun|sign-?in|passport|/login",
                        _ => r"sign-?in|passport|/login",
                    };
                    if call(regex(p, pattern, "i")?, c"test", &[href])?.truthy()? {
                        p.set(c"hitLogin", flag(p, true)?)?;
                        return Ok(href);
                    }
                    let s = ctx(p, &[("href", href)])?;
                    then(
                        call(
                            p.get(c"page")?,
                            c"evaluate",
                            &[text(p, "document.readyState")?],
                        )?,
                        s,
                        |s, a| {
                            if a[0].is_string("complete")? {
                                s.get(c"href")
                            } else {
                                null(s)
                            }
                        },
                    )
                },
            )
        })?;
        call(
            p.get(c"page")?,
            c"waitFor",
            &[
                predicate,
                fields(
                    p,
                    &[(
                        "timeoutMs",
                        if k == "claude" {
                            num(p, (v.get(c"timeout")?.number()? / 2.).floor())?
                        } else {
                            v.get(c"timeout")?
                        },
                    )],
                )?,
            ],
        )
    })?;
    then(job, p, |p, a| {
        let k = kind(p.get(c"vendor")?)?;
        if !a[0].truthy()? {
            return status(
                p,
                "unavailable",
                match k.as_str() {
                    "claude" => "usage page never settled",
                    "aliyun" => "阿里云控制台加载超时",
                    _ => "kimi 订阅页加载超时",
                },
            );
        }
        p.set(c"settled", a[0])?;
        if p.get(c"hitLogin")?.truthy()? {
            return status(
                p,
                "needs_login",
                match k.as_str() {
                    "claude" => "claude.ai 登录态缺失，点余量徽标可打开登录窗口",
                    "aliyun" => "aliyun.com 登录态已失效，点余量徽标可重新登录",
                    _ => "kimi.com 登录态已失效，点余量徽标可重新登录",
                },
            );
        }
        if k == "claude" {
            return then(
                claude_api(p.get(c"vendor")?, p.get(c"page")?)?,
                p,
                |p, a| {
                    if a[0].truthy()? {
                        Ok(a[0])
                    } else {
                        panel(p, &mut [])
                    }
                },
            );
        }
        panel(p, &mut [])
    })
}
pub(super) fn subscription<'a>(v: L<'a>, m: L<'a>) -> Result<L<'a>> {
    let m = if m.undefined()? { managed(v)? } else { m };
    let p = ctx(v, &[("vendor", v), ("managed", m)])?;
    let job = then(invoke(m, c"attachManaged", &[])?, p, |p, a| {
        fields(p, &[("browser", a[0])])
    })?;
    let job = recover(job, p, |p, a| {
        let unavailable = a[0].optional(c"code")?.is_string("chrome_unavailable")?;
        fields(
            p,
            &[(
                "failure",
                failure(
                    p,
                    if unavailable {
                        "chrome_unavailable"
                    } else {
                        "unavailable"
                    },
                    a[0],
                    "managed browser attach failed",
                )?,
            )],
        )
    })?;
    then(job, p, |p, a| {
        if a[0].get(c"failure")?.truthy()? {
            return a[0].get(c"failure");
        }
        let b = a[0].get(c"browser")?;
        p.set(c"browser", b)?;
        let k = kind(p.get(c"vendor")?)?;
        let job = then(
            invoke(
                p.get(c"managed")?,
                c"getCookies",
                &[
                    text(
                        p,
                        if k == "aliyun" {
                            "aliyun.com"
                        } else {
                            "kimi.com"
                        },
                    )?,
                    fields(p, &[("browser", b)])?,
                ],
            )?,
            p,
            |p, a| {
                let k = kind(p.get(c"vendor")?)?;
                if length(a[0])? == 0 {
                    return status(
                        p,
                        "needs_login",
                        if k == "aliyun" {
                            "托管浏览器中没有 aliyun.com 登录态，点余量徽标可打开登录窗口"
                        } else {
                            "托管浏览器中没有 kimi.com 登录态，点余量徽标可打开登录窗口"
                        },
                    );
                }
                let callback = function(p.get(c"vendor")?, "readMembership", 1, 1, |p, a| {
                    read(p, a[0])
                })?;
                call(
                    p.get(c"managed")?,
                    c"withPage",
                    &[callback, fields(p, &[("browser", p.get(c"browser")?)])?],
                )
            },
        )?;
        let job = recover(job, p, |p, a| {
            failure(
                p,
                "unavailable",
                a[0],
                if kind(p.get(c"vendor")?)? == "aliyun" {
                    "console page scrape failed"
                } else {
                    "subscription page scrape failed"
                },
            )
        })?;
        finally(job, p, close_browser)
    })
}
pub(super) fn aliyun_api(p: L<'_>) -> Result<L<'_>> {
    let api = defaulted_methods(
        p,
        &[
            ("aliyunPanelReady", 1, 1, |_, a| {
                parse::ready(a[0], "aliyun")
            }),
            ("summarizeAliyunUsageText", 1, 2, |p, a| {
                parse::summary(a[0], with_default(a[1], date_now(p)?)?, "aliyun")
            }),
            ("fetchAliyunConsolePage", 0, 1, |p, a| {
                async_result(p, || subscription(p, a[0]))
            }),
            ("fetchAliyunUsage", 0, 2, |p, a| {
                let s = ctx(
                    p,
                    &[
                        ("vendor", p),
                        ("at", with_default(a[0], date_now(p)?)?),
                        ("deps", default_object(a[1])?),
                    ],
                )?;
                async_result(s, || {
                    let c = s.get(c"deps")?.get(c"console")?;
                    let job = if callable(c)? {
                        async_result(s, || c.call_plain(&[]))?
                    } else {
                        subscription(p, undef(p)?)?
                    };
                    let job = recover(job, s, |p, a| failure(p, "unavailable", a[0], ""))?;
                    then(job, s, |p, a| {
                        let r = a[0];
                        let st = r.optional(c"status")?;
                        if st.is_string("ok")? {
                            return copy(
                                r,
                                &[("fetchedAt", or(r.get(c"fetchedAt")?, p.get(c"at")?)?)],
                            );
                        }
                        if st.is_string("needs_login")? {
                            return fields(
                                p,
                                &[
                                    ("status", text(p, "needs_login")?),
                                    ("error", r.get(c"error")?),
                                    ("loginUrl", p.get(c"vendor")?.get(c"url")?),
                                ],
                            );
                        }
                        fields(
                            p,
                            &[
                                ("status", or(st, text(p, "unavailable")?)?),
                                (
                                    "error",
                                    or(
                                        r.optional(c"error")?,
                                        text(p, "aliyun console scrape failed")?,
                                    )?,
                                ),
                                ("fetchedAt", p.get(c"at")?),
                            ],
                        )
                    })
                })
            }),
        ],
    )?;
    api.set(c"ALIYUN_CONSOLE_URL", p.get(c"url")?)?;
    Ok(api)
}

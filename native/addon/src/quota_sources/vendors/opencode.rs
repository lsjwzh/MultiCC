use super::*;
fn script_wait<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let predicate = function(p, "usageScripts", 0, 0, |p, _| {
        then(
            call(
                p.get(c"page")?,
                c"evaluate",
                &[text(
                    p,
                    r#"[...document.querySelectorAll("script")].map(s=>s.textContent||"").join("\n").slice(0,262144)"#,
                )?],
            )?,
            p,
            |p, a| {
                let value = a[0];
                if value.kind()? != sys::ValueType::napi_string {
                    return null(p);
                }
                p.set(c"lastScriptText", value)?;
                if contains(value, text(p, "usagePercent")?)? {
                    Ok(value)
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
                fields(
                    p,
                    &[
                        (
                            "timeoutMs",
                            num(
                                p,
                                (p.get(c"vendor")?.get(c"timeout")?.number()? / 2.).floor(),
                            )?,
                        ),
                        ("intervalMs", num(p, 800.)?),
                    ],
                )?,
            ],
        )?,
        p,
        |p, a| {
            let script = or(a[0], or(p.get(c"lastScriptText")?, text(p, "")?)?)?;
            if !script.truthy()? {
                return status(p, "unavailable", "script tags missing");
            }
            let parsed = parse::opencode(script)?;
            if !parsed.truthy()? {
                return status(p, "unavailable", "usage literals not found in HTML");
            }
            let url = p.get(c"finalUrl")?;
            let m = call(regex(p, r"/workspace/([^/?#]+)", "")?, c"exec", &[url])?;
            fields(
                p,
                &[
                    ("status", text(p, "ok")?),
                    (
                        "workspaceId",
                        if m.truthy()? { m.element(1)? } else { null(p)? },
                    ),
                    ("fetchedAt", date_now(p)?),
                    ("url", url),
                    ("usage", parsed),
                ],
            )
        },
    )
}
fn navigate_go<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let u = p.get(c"finalUrl")?;
    if matches(u, r"/workspace/[^/?#]+$")? && !matches(u, r"/go$")? {
        let url = cat(p, &[replace(u, r"/$", "", "")?, text(p, "/go")?])?;
        let j = then(invoke(p.get(c"page")?, c"navigate", &[url])?, p, |p, _| {
            fields(p, &[("ok", flag(p, true)?)])
        })?;
        let j = recover(j, p, |p, a| {
            fields(
                p,
                &[(
                    "failure",
                    status(
                        p,
                        "unavailable",
                        &format!("navigate to /go failed: {}", strv(a[0].get(c"message")?)?),
                    )?,
                )],
            )
        })?;
        return then(j, p, |p, a| {
            if a[0].get(c"failure")?.truthy()? {
                a[0].get(c"failure")
            } else {
                script_wait(p, &mut [])
            }
        });
    }
    script_wait(p, &mut [])
}
pub(super) fn page<'a>(v: L<'a>, page: L<'a>) -> Result<L<'a>> {
    let p = ctx(v, &[("vendor", v), ("page", page)])?;
    let job = then(
        invoke(page, c"enable", &[strings(p, &["Runtime", "Page"])?])?,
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
        let predicate = function(p, "opencodeSettled", 0, 0, |p, _| {
            then(call(p.get(c"page")?,c"evaluate",&[text(p,"JSON.stringify({u:location.href,r:document.readyState,h:document.documentElement?document.documentElement.outerHTML.length:0})")?])?,p,|p,a|{let js=p.catch(||parse(a[0]))?.unwrap_or(null(p)?);let u=js.optional(c"u")?;if !js.truthy()?||!u.truthy()?{return null(p)}else if matches(u,r"auth\.opencode\.ai/authorize")?&&js.get(c"h")?.number()?>200.{return Ok(u)}else if matches(u,r"/workspace/[^/?#]+")?&&js.get(c"r")?.is_string("complete")?{return Ok(u)}null(p)})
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
                        num(
                            p,
                            (p.get(c"vendor")?.get(c"timeout")?.number()? / 2.).floor(),
                        )?,
                    )],
                )?,
            ],
        )
    })?;
    then(job, p, |p, a| {
        let u = a[0];
        if !u.truthy()? {
            return status(p, "unavailable", "page never settled");
        }
        p.set(c"finalUrl", u)?;
        if matches(u, r"auth\.opencode\.ai/authorize")? {
            return then(
                call(
                    p.get(c"page")?,
                    c"evaluate",
                    &[text(
                        p,
                        r#"document.body?document.body.innerText.slice(0,500):"""#,
                    )?],
                )?,
                p,
                |p, a| {
                    if call(
                        regex(p, "Continue with GitHub|Continue with Google", "i")?,
                        c"test",
                        &[or(a[0], text(p, "")?)?],
                    )?
                    .truthy()?
                    {
                        status(
                            p,
                            "needs_login",
                            "opencode.ai login required in this Chrome",
                        )
                    } else {
                        navigate_go(p, &mut [])
                    }
                },
            );
        }
        navigate_go(p, &mut [])
    })
}
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    let api = defaulted_methods(
        p,
        &[
            ("parseUsage", 1, 1, |_, a| parse::opencode(a[0])),
            ("readUsageFromPage", 1, 1, |p, a| {
                async_result(p, || page(p, a[0]))
            }),
            ("fetchOpenCodeUsage", 0, 0, |p, _| {
                async_result(p, || {
                    then(
                        call(module(p, c"zen")?, c"fetchZenGoUsage", &[])?,
                        p,
                        |p, a| {
                            if a[0].optional(c"status")?.is_string("ok")? {
                                return Ok(a[0]);
                            }
                            let s = ctx(p, &[("api", a[0])])?;
                            then(browser_sources(p)?, s, |p, a| {
                                let st = a[0].get(c"status")?;
                                if st.is_string("ok")?
                                    || st.is_string("needs_login")?
                                    || st.is_string("chrome_unavailable")?
                                {
                                    Ok(a[0])
                                } else {
                                    or(p.get(c"api")?, a[0])
                                }
                            })
                        },
                    )
                })
            }),
        ],
    )?;
    api.set(c"OPENCODE_AUTH_URL", p.get(c"url")?)?;
    Ok(api)
}

use super::*;
mod claude;
mod kimi;
mod opencode;
mod pages;
mod qoder;
fn kind(p: L<'_>) -> Result<String> {
    strv(p.get(c"kind")?)
}
fn managed(p: L<'_>) -> Result<L<'_>> {
    call(module(p, c"managed")?, c"getManagedQuotaBrowser", &[])
}
fn close_browser<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    call(p.get(c"browser")?, c"close", &[])?;
    undef(p)
}
fn result<'a>(p: L<'a>, source: &str, url: L<'a>, summary: L<'a>, body: L<'a>) -> Result<L<'a>> {
    let out = fields(
        p,
        &[
            ("status", text(p, "ok")?),
            ("fetchedAt", date_now(p)?),
            ("source", text(p, source)?),
            ("url", url),
            ("summary", summary),
        ],
    )?;
    if !body.undefined()? {
        out.set(c"text", slice(string(body)?, 0., Some(2000.))?)?;
    }
    Ok(out)
}
fn browser_sources(p: L<'_>) -> Result<L<'_>> {
    let p = ctx(
        p,
        &[
            ("vendor", p),
            ("index", num(p, 0.)?),
            ("managed", managed(p)?),
        ],
    )?;
    browser_next(p, &mut [])
}
fn browser_next<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let i = p.get(c"index")?.number()?;
    let v = p.get(c"vendor")?;
    let _vendor_kind = kind(v)?;
    if i >= 2. {
        let login = p.get(c"lastNeedsLogin")?;
        if login.truthy()? {
            return Ok(login);
        }
        if !p.get(c"anyAttached")?.truthy()? {
            return status(
                p,
                "chrome_unavailable",
                "托管浏览器启动失败且没有可连的 Chrome 调试端点",
            );
        }
        return or(
            p.get(c"lastUnavailable")?,
            status(p, "unavailable", "所有浏览器来源都未能取得用量")?,
        );
    }
    p.set(c"index", num(p, i + 1.)?)?;
    p.set(
        c"label",
        text(p, if i == 0. { "managed" } else { "user-chrome" })?,
    )?;
    let browser_owner = if i == 0. {
        p.get(c"managed")?
    } else {
        v.get(c"chrome")?
    };
    p.set(c"browserOwner", browser_owner)?;
    let attach = invoke(
        browser_owner,
        if i == 0. { c"attachManaged" } else { c"attach" },
        &[],
    )?;
    let attach = then(attach, p, |p, a| fields(p, &[("browser", a[0])]))?;
    let attach = recover(attach, p, |p, a| {
        let k = kind(p.get(c"vendor")?)?;
        if k == "qoder" || a[0].optional(c"code")?.is_string("chrome_unavailable")? {
            fields(p, &[("skip", flag(p, true)?)])
        } else {
            fields(p, &[("error", a[0])])
        }
    })?;
    then(attach, p, |p, a| {
        if a[0].get(c"skip")?.truthy()? {
            return browser_next(p, &mut []);
        }
        let error = a[0].get(c"error")?;
        if error.truthy()? {
            return failure(p, "unavailable", error, "");
        }
        let browser = a[0].get(c"browser")?;
        p.set(c"browser", browser)?;
        let k = kind(p.get(c"vendor")?)?;
        if k == "qoder" {
            p.set(c"anyAttached", flag(p, true)?)?;
            return qoder::browser(p);
        }
        let v = p.get(c"vendor")?;
        let callback = function(v, "readQuotaPage", 1, 1, |v, a| pages::read(v, a[0]))?;
        let job = invoke(
            p.get(c"browserOwner")?,
            c"withPage",
            &[callback, fields(p, &[("browser", browser)])?],
        )?;
        let job = finally(job, p, close_browser)?;
        let job = then(job, p, |p, a| {
            p.set(c"anyAttached", flag(p, true)?)?;
            let r = a[0];
            if r.get(c"status")?.is_string("ok")? {
                return copy(r, &[("source", p.get(c"label")?)]);
            }
            if r.get(c"status")?.is_string("needs_login")? {
                p.set(c"lastNeedsLogin", r)?;
            } else {
                p.set(c"lastUnavailable", r)?;
            }
            browser_next(p, &mut [])
        })?;
        recover(job, p, |p, a| {
            if a[0].optional(c"code")?.is_string("chrome_unavailable")? {
                browser_next(p, &mut [])
            } else {
                failure(p, "unavailable", a[0], "")
            }
        })
    })
}
pub(super) fn api<'a>(p: L<'a>, kind_name: &str) -> Result<L<'a>> {
    let p = ctx(p, &[("kind", text(p, kind_name)?)])?;
    let (url, env_url, timeout, default_ms) = match kind_name {
        "claude" => (
            "https://claude.ai/settings/usage",
            Some(c"CLAUDE_QUOTA_URL"),
            c"CLAUDE_QUOTA_TIMEOUT_MS",
            15000.,
        ),
        "opencode" => (
            "https://opencode.ai/auth",
            Some(c"OPENCODE_QUOTA_URL"),
            c"OPENCODE_QUOTA_TIMEOUT_MS",
            10000.,
        ),
        "qoder" => (
            "https://qoder.com.cn/account/usage",
            None,
            c"QODER_QUOTA_TIMEOUT_MS",
            15000.,
        ),
        "aliyun" => (
            "https://bailian.console.aliyun.com/",
            None,
            c"ALIYUN_QUOTA_TIMEOUT_MS",
            15000.,
        ),
        _ => (
            "https://www.kimi.com/membership/subscription?tab=quota",
            None,
            c"KIMI_QUOTA_TIMEOUT_MS",
            15000.,
        ),
    };
    p.set(
        c"url",
        if let Some(key) = env_url {
            or(env(p)?.get(key)?, text(p, url)?)?
        } else {
            text(p, url)?
        },
    )?;
    p.set(c"timeout", env_number(p, timeout, default_ms)?)?;
    if ["claude", "opencode", "qoder"].contains(&kind_name) {
        let key = match kind_name {
            "claude" => c"CLAUDE_QUOTA_CDP_PORT",
            "opencode" => c"OPENCODE_QUOTA_CDP_PORT",
            _ => c"QODER_QUOTA_CDP_PORT",
        };
        let extra = array(p)?;
        let port = env(p)?.get(key)?;
        if port.truthy()? {
            push(extra, port)?;
        }
        let chrome = module(p, c"chrome")?;
        p.set(
            c"chrome",
            call(
                chrome,
                c"createChromeCdp",
                &[fields(
                    p,
                    &[
                        ("ports", call(chrome, c"portsFromEnv", &[env(p)?, extra])?),
                        (
                            "profileDirs",
                            call(chrome, c"profileDirsFromEnv", &[env(p)?])?,
                        ),
                        ("commandTimeoutMs", p.get(c"timeout")?),
                    ],
                )?],
            )?,
        )?;
    }
    let api = match kind_name {
        "codex" => unreachable!(),
        "kimi" => kimi::api(p)?,
        "qoder" => qoder::api(p)?,
        "claude" => claude::api(p)?,
        "opencode" => opencode::api(p)?,
        _ => pages::aliyun_api(p)?,
    };
    Ok(api)
}

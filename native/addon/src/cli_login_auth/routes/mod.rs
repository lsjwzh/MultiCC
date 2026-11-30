//! Management and login-only endpoints for the two native CLI auth providers.
mod login;

use crate::event_push_ports::util::*;
use napi_derive::napi;

fn kimi(ctx: L<'_>) -> Result<bool> {
    ctx.get(c"kimi")?.is_true()
}

fn bounded<'a>(v: L<'a>, max: f64) -> Result<L<'a>> {
    let value = string(coalesce(v, text(v, "")?)?)?;
    let clean = call(
        value,
        c"replace",
        &[regex(v, r"[\x00-\x1f\x7f]", "g")?, text(v, " ")?],
    )?;
    slice(call(clean, c"trim", &[])?, 0., Some(max))
}

fn allowed(v: L<'_>, values: &[&str]) -> Result<bool> {
    for choice in values {
        if v.is_string(choice)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn status(ctx: L<'_>) -> Result<L<'_>> {
    let is_kimi = kimi(ctx)?;
    let auth = ctx.get(c"auth")?;
    let raw = call(
        auth,
        if is_kimi {
            c"getKimiAuthStatus"
        } else {
            c"getZcodeAuthStatus"
        },
        &[],
    )?;
    let raw = if object(raw)? && !raw.nullish()? {
        raw
    } else {
        obj(ctx)?
    };
    let out = fields(
        ctx,
        &[("configured", flag(ctx, raw.get(c"configured")?.is_true()?)?)],
    )?;
    if !is_kimi {
        out.set(
            c"provider",
            or(bounded(raw.get(c"provider")?, 160.)?, null(ctx)?)?,
        )?;
    }
    out.set(c"hasKey", flag(ctx, raw.get(c"hasKey")?.is_true()?)?)?;
    let src = raw.get(c"source")?;
    let valid = if is_kimi {
        &["none", "env_key", "credentials"]
    } else {
        &["none", "cli_config", "desktop_available"]
    };
    out.set(
        c"source",
        if allowed(src, valid)? {
            src
        } else {
            text(ctx, "none")?
        },
    )?;
    if !is_kimi {
        let kind = raw.get(c"kind")?;
        out.set(
            c"kind",
            if allowed(kind, &["anthropic", "openai-compatible", "openai"])? {
                kind
            } else {
                null(ctx)?
            },
        )?;
        out.set(
            c"model",
            or(bounded(raw.get(c"model")?, 240.)?, null(ctx)?)?,
        )?;
    }
    Ok(out)
}

fn wrapped<'a>(value: L<'a>, ok: bool) -> Result<L<'a>> {
    let out = fields(value, &[("ok", flag(value, ok)?)])?;
    out.spread_from(value)?;
    Ok(out)
}
fn code<'a>(ctx: L<'a>, ok: bool, label: &str) -> Result<L<'a>> {
    fields(ctx, &[("ok", flag(ctx, ok)?), ("code", text(ctx, label)?)])
}
fn message<'a>(ctx: L<'a>, ok: bool, label: &str, detail: &str) -> Result<L<'a>> {
    let out = code(ctx, ok, label)?;
    out.set(c"message", text(ctx, detail)?)?;
    Ok(out)
}
fn available(ctx: L<'_>) -> Result<L<'_>> {
    call(
        ctx.get(c"auth")?,
        if kimi(ctx)? {
            c"isKimiLoginAvailable"
        } else {
            c"isZcodeLoginAvailable"
        },
        &[],
    )
}
fn status_route<'a>(ctx: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let res = a[1];
    let is_kimi = kimi(ctx)?;
    let result = (|| {
        let mut dto = status(ctx)?;
        if is_kimi {
            dto = wrapped(dto, true)?;
        } else {
            let desktop = call(ctx.get(c"auth")?, c"detectDesktopApiKeys", &[])?;
            let providers = array(ctx)?;
            keys(desktop)?.for_each(|id| {
                push(
                    providers,
                    fields(ctx, &[("id", id), ("hasKey", flag(ctx, true)?)])?,
                )
            })?;
            dto.set(c"loginAvailable", available(ctx)?)?;
            dto.set(c"desktopProviders", providers)?;
        }
        if is_kimi {
            dto.set(c"loginAvailable", available(ctx)?)?;
        }
        send(res, None, dto)
    })();
    if let Err(e) = result {
        caught_value(ctx, e)?;
        error(
            res,
            500,
            if is_kimi {
                "kimi auth status failed"
            } else {
                "zcode auth status failed"
            },
            false,
        )?;
    }
    undef(ctx)
}
fn check<'a>(ctx: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let res = a[1];
    let auth = ctx.get(c"auth")?;
    let is_kimi = kimi(ctx)?;
    let result = (|| {
        let facts = if is_kimi {
            call(auth, c"ensureKimiAuth", &[null(ctx)?])?
        } else {
            call(auth, c"ensureZcodeAuth", &[])?
        };
        let good = facts.optional(c"ok")?.truthy()?;
        let dto = if good {
            let out = fields(ctx, &[("ok", flag(ctx, true)?)])?;
            let source = facts.get(c"source")?;
            if !is_kimi {
                out.set(
                    c"provider",
                    or(bounded(facts.get(c"provider")?, 160.)?, null(ctx)?)?,
                )?;
            }
            out.set(
                c"source",
                if is_kimi || allowed(source, &["cli_config", "multicc_provider"])? {
                    source
                } else {
                    text(ctx, "cli_config")?
                },
            )?;
            out
        } else if is_kimi {
            let out = code(ctx, false, "configuration_required")?;
            out.set(
                c"message",
                if facts.truthy()? {
                    facts.get(c"message")?
                } else {
                    facts
                },
            )?;
            out.set(
                c"loginAvailable",
                flag(ctx, facts.optional(c"loginAvailable")?.truthy()?)?,
            )?;
            out
        } else {
            message(ctx,false,"configuration_required","ZCode 原生连接尚未配置。请选择 MultiCC Provider，或配置 Z.ai Coding Plan / API Key。")?
        };
        send(res, None, dto)
    })();
    if let Err(e) = result {
        caught_value(ctx, e)?;
        send(
            res,
            Some(500),
            message(
                ctx,
                false,
                "check_failed",
                if is_kimi {
                    "Kimi 配置检查失败"
                } else {
                    "ZCode 配置检查失败"
                },
            )?,
        )?;
    }
    undef(ctx)
}
fn put_key<'a>(ctx: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let res = a[1];
    let is_kimi = kimi(ctx)?;
    let result = (|| {
        let body = a[0].get(c"body")?;
        let trim = |key| call(fallback(body.get(key)?, "".into())?, c"trim", &[]);
        let provider = if is_kimi {
            undef(ctx)?
        } else {
            trim(c"providerId")?
        };
        let key = trim(c"apiKey")?;
        let base = fields(ctx, &[("baseURL", or(trim(c"baseURL")?, undef(ctx)?)?)])?;
        if !key.truthy()? || (!is_kimi && !provider.truthy()?) {
            return error(
                res,
                400,
                if is_kimi {
                    "apiKey is required"
                } else {
                    "providerId and apiKey are required"
                },
                false,
            );
        }
        let auth = ctx.get(c"auth")?;
        let value = if is_kimi {
            call(auth, c"setKimiApiKey", &[key, base])?
        } else {
            call(auth, c"setZcodeApiKey", &[provider, key, base])?
        };
        send(res, None, wrapped(value, true)?)?;
        undef(ctx)
    })();
    match result {
        Ok(v) => Ok(v),
        Err(e) => {
            caught_value(ctx, e)?;
            error(
                res,
                400,
                if is_kimi {
                    "Kimi API Key 配置失败"
                } else {
                    "invalid ZCode API key configuration"
                },
                false,
            )?;
            undef(ctx)
        }
    }
}
fn sync_key<'a>(ctx: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let res = a[1];
    let result = (|| {
        let v = call(ctx.get(c"auth")?, c"syncDesktopKeyToCli", &[])?;
        if v.get(c"synced")?.truthy()? {
            return send(res, None, wrapped(v, true)?);
        }
        let out=fields(ctx,&[("ok",flag(ctx,false)?),("code",or(v.get(c"reason")?,text(ctx,"sync_failed")?)?),
                          ("message",text(ctx,"未在 ZCode 桌面端配置中检测到 API Key。请先在桌面端设置 API Key，或手动填写。")?)])?;
        send(res, Some(400), out)
    })();
    if let Err(e) = result {
        caught_value(ctx, e)?;
        error(res, 500, "zcode auth sync failed", false)?;
    }
    undef(ctx)
}
fn mount<'a>(ports: L<'a>, a: &mut [L<'a>], is_kimi: bool, login_only: bool) -> Result<L<'a>> {
    let app = a[0];
    let family = if is_kimi { "kimi" } else { "zcode" };
    if !callable(app.optional(c"get")?)?
        || !callable(app.optional(c"post")?)?
        || (is_kimi && !callable(app.optional(c"put")?)?)
    {
        return Err(ports.type_error(&format!(
            "[{family}-auth] Express-compatible app is required"
        )));
    }
    let deps = default_object(a[1])?;
    let auth = deps.get(if is_kimi { c"kimiAuth" } else { c"zcodeAuth" })?;
    let auth = if auth.truthy()? {
        auth
    } else {
        call(ports, c"auth", &[text(ports, family)?])?
    };
    let ctx = fields(ports, &[("auth", auth), ("kimi", flag(ports, is_kimi)?)])?;
    if is_kimi {
        ctx.set(
            c"getBrowser",
            or(deps.get(c"getBrowser")?, ports.get(c"getBrowser")?)?,
        )?;
        for (key, ms) in [(c"loginWaitMs", 300000.), (c"urlCaptureMs", 30000.)] {
            let v = deps.get(key)?;
            ctx.set(
                key,
                if call(v.global()?.get(c"Number")?, c"isFinite", &[v])?.is_true()? {
                    v
                } else {
                    num(ctx, ms)?
                },
            )?;
        }
    }
    let route = |verb, suffix: &str, name: &'static str, cb: Action| -> Result<()> {
        call(
            app,
            verb,
            &[
                text(app, &format!("/api/{family}/auth{suffix}"))?,
                function(ctx, name, 2, 2, cb)?,
            ],
        )?;
        Ok(())
    };
    if !login_only {
        route(c"get", "", "authStatus", status_route)?;
        if is_kimi {
            route(c"get", "/check", "check", check)?;
        } else {
            route(c"post", "/sync", "sync", sync_key)?;
        }
        route(c"put", "", "setKey", put_key)?;
    }
    route(c"post", "/login", "login", login::start)?;
    if !is_kimi && !login_only {
        route(c"get", "/check", "check", check)?;
    }
    undef(ports)
}

#[napi]
pub fn cli_auth_routes_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(defaulted_methods(
        p,
        &[
            ("mountZcodeAuthRoutes", 1, 2, |p, a| {
                mount(p, a, false, false)
            }),
            ("mountZcodeAuthLoginRoute", 1, 2, |p, a| {
                mount(p, a, false, true)
            }),
            ("mountKimiAuthRoutes", 1, 2, |p, a| mount(p, a, true, false)),
            ("mountKimiAuthLoginRoute", 1, 2, |p, a| {
                mount(p, a, true, true)
            }),
        ],
    )?
    .raw())
}

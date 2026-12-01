//! Power write policy, authorization sequencing and the shared mutation queue.
//! Host ports retain existing OS services and filesystem ABI, not policy.
use crate::host_api::*;
use napi_derive::napi;
use std::ffi::CStr;
fn ports(s: L<'_>) -> Result<L<'_>> {
    s.get(c"ports")
}
fn deps(s: L<'_>) -> Result<L<'_>> {
    s.get(c"deps")
}
fn service<'a>(s: L<'a>, key: &CStr, factory: &CStr) -> Result<L<'a>> {
    let v = deps(s)?.get(key)?;
    if v.truthy()? {
        Ok(v)
    } else {
        call(ports(s)?, factory, &[])
    }
}
fn password(s: L<'_>) -> Result<L<'_>> {
    service(s, c"unlockPassword", c"getUnlockPassword")
}
fn preferences(s: L<'_>) -> Result<L<'_>> {
    service(s, c"powerPreferences", c"getPowerPreferences")
}
fn probe(s: L<'_>) -> Result<L<'_>> {
    service(s, c"unlockProbe", c"getUnlockProbe")
}
fn power(s: L<'_>) -> Result<L<'_>> {
    deps(s)?.get(c"macosPower")
}
fn reply<'a>(s: L<'a>, body: L<'a>) -> Result<L<'a>> {
    send(s.get(c"res")?, None, body)
}
fn fail<'a>(s: L<'a>, code: i32, message: &str) -> Result<L<'a>> {
    error(s.get(c"res")?, code, message, false)
}
fn auth(s: L<'_>, ui: bool) -> Result<L<'_>> {
    recover(
        async_result(s, || {
            call(
                probe(s)?,
                c"probe",
                &[fields(s, &[("allowUI", flag(s, ui)?)])?],
            )
        })?,
        s,
        |s, _| {
            fields(
                s,
                &[
                    ("state", text(s, "unavailable")?),
                    ("detail", text(s, "probe-failed")?),
                ],
            )
        },
    )
}
fn read_pump(s: L<'_>) -> Result<L<'_>> {
    if !s.get(c"pending")?.truthy()? {
        return s.get(c"value");
    }
    let ok = function(s, "resume", 1, 1, |s, a| read_resume(s, true, a[0]))?;
    let no = function(s, "reject", 1, 1, |s, a| read_resume(s, false, a[0]))?;
    call(resolved(s.get(c"value")?)?, c"then", &[ok, no])
}
fn read_resume<'a>(s: L<'a>, ok: bool, v: L<'a>) -> Result<L<'a>> {
    let addon = s.get(c"addon")?;
    let next = call(addon, c"hostPowerSettingsResume", &[s, flag(s, ok)?, v])?;
    read_pump(next)
}
fn read_settings<'a>(p: L<'a>, d: L<'a>, r: L<'a>) -> Result<L<'a>> {
    async_result(p, || {
        let addon = p.get(c"addon")?;
        let s = call(addon, c"hostPowerSettingsStart", &[d, r, p])?;
        s.set(c"addon", addon)?;
        read_pump(s)
    })
}
fn read_reply(s: L<'_>) -> Result<L<'_>> {
    then(
        read_settings(ports(s)?, deps(s)?, s.get(c"req")?)?,
        s,
        |s, a| {
            let body = fields(s, &[("ok", flag(s, true)?)])?;
            body.spread_from(a[0])?;
            reply(s, body)
        },
    )
}
fn apply(s: L<'_>) -> Result<L<'_>> {
    if s.get(c"op")?.is_string("lid")? {
        then(
            call(power(s)?, c"setLidSleepPrevention", &[s.get(c"enabled")?])?,
            s,
            |s, _| read_reply(s),
        )
    } else {
        call(preferences(s)?, c"write", &[s.get(c"enabled")?])?;
        read_reply(s)
    }
}
fn ready(s: L<'_>) -> Result<L<'_>> {
    then(call(password(s)?, c"hasPassword", &[])?, s, |s, a| {
        if !a[0].truthy()? {
            send(
                s.get(c"res")?,
                Some(409),
                fields(
                    s,
                    &[
                        ("code", text(s, "unlock_setup_required")?),
                        (
                            "error",
                            text(s, "请先在这台 Mac 的全局设置中保存登录密码，再开启此功能。")?,
                        ),
                    ],
                )?,
            )?;
            return undef(s);
        }
        then(auth(s, false)?, s, |s, a| {
            let authorization = a[0];
            if authorization.get(c"state")?.is_string("authorized")? {
                return apply(s);
            }
            let code = if authorization
                .get(c"state")?
                .is_string("permissions-required")?
            {
                "unlock_permissions_required"
            } else {
                "unlock_authorization_required"
            };
            let mut message = authorization.get(c"message")?;
            if !message.truthy()? {
                let detail = authorization.get(c"detail")?;
                message = text(
                    s,
                    if detail.is_string("agent-not-executable")? {
                        "MultiCC Agent 的安装不完整（程序没有执行权限）。请在这台 Mac 上重启 MultiCC，它会自动修好。"
                    } else if detail.is_string("agent-not-installed")? {
                        "这台 Mac 上还没装 MultiCC Agent。请重启 MultiCC，它会自动装好。"
                    } else if detail.is_string("agent-update-required")? {
                        "MultiCC Agent 需要随 MultiCC 一起更新，请重启 MultiCC。"
                    } else {
                        "自动解锁尚未准备好，请在这台 Mac 的全局设置中点击「检查授权」。"
                    },
                )?;
            }
            send(
                s.get(c"res")?,
                Some(409),
                fields(
                    s,
                    &[
                        ("code", text(s, code)?),
                        ("authorization", authorization),
                        ("error", message),
                    ],
                )?,
            )?;
            undef(s)
        })
    })
}
fn start(s: L<'_>) -> Result<L<'_>> {
    let op = s.get(c"op")?;
    if op.is_string("lid")? || op.is_string("auto")? {
        if !call(power(s)?, c"isAvailable", &[])?.truthy()? {
            return fail(s, 400, "This setting is only available on macOS");
        }
        let enabled = s.get(c"req")?.get(c"body")?.optional(c"enabled")?;
        if enabled.kind()? != sys::ValueType::napi_boolean {
            return fail(s, 400, "enabled must be a boolean");
        }
        s.set(c"enabled", enabled)?;
        if op.is_string("lid")? {
            return if enabled.truthy()? {
                ready(s)
            } else {
                apply(s)
            };
        }
        return then(call(power(s)?, c"getLidModeSettings", &[])?, s, |s, a| {
            if !s.get(c"enabled")?.truthy()? && a[0].get(c"enabled")?.truthy()? {
                return fail(s, 409, "关盖运行需要自动解锁。请先关闭「关盖运行」。");
            }
            if s.get(c"enabled")?.truthy()? {
                return ready(s);
            }
            then(call(probe(s)?, c"runtimeReady", &[])?, s, |s, a| {
                if !a[0].truthy()? {
                    return fail(
                        s,
                        409,
                        "MultiCC Agent 尚未更新或未启动，请在这台 Mac 上重启 MultiCC 后再试。",
                    );
                }
                apply(s)
            })
        });
    }
    if !call(deps(s)?, c"isLocalRequest", &[s.get(c"req")?])?.truthy()? {
        return fail(
            s,
            403,
            if op.is_string("authorize")? {
                "仅可在本机检查授权"
            } else {
                "请在这台 Mac 上打开全局设置，保存登录密码。"
            },
        );
    }
    let pw = password(s)?;
    if op.is_string("authorize")? {
        return then(call(pw, c"hasPassword", &[])?, s, |s, a| {
            if a[0].truthy()? {
                then(auth(s, true)?, s, authorized)
            } else {
                authorized(s, &mut [fields(s, &[("state", text(s, "no-password")?)])?])
            }
        });
    }
    s.set(c"password", pw)?;
    if !call(pw, c"isAvailable", &[])?.truthy()? {
        return fail(s, 400, "This setting is only available on macOS");
    }
    if op.is_string("clear")? {
        return then(call(power(s)?, c"getLidModeSettings", &[])?, s, |s, a| {
            if a[0].get(c"enabled")?.truthy()? {
                return fail(s, 409, "请先关闭「关盖运行」，再删除已保存的密码。");
            }
            call(preferences(s)?, c"write", &[flag(s, false)?])?;
            then(
                call(s.get(c"password")?, c"clearPassword", &[])?,
                s,
                |s, _| {
                    reply(
                        s,
                        fields(s, &[("ok", flag(s, true)?), ("set", flag(s, false)?)])?,
                    )
                },
            )
        });
    }
    let value = s.get(c"req")?.get(c"body")?.optional(c"password")?;
    if value.kind()? != sys::ValueType::napi_string || !value.truthy()? {
        return fail(s, 400, "password is required");
    }
    if value.get(c"length")?.number()? > ports(s)?.get(c"maxPasswordLength")?.number()? {
        return fail(s, 400, "password is too long");
    }
    s.set(c"value", value)?;
    let prefs = preferences(s)?;
    // The JS call expression resolves both methods before awaiting hasPassword.
    s.set(c"preferences", prefs)?;
    s.set(c"writePreference", prefs.get(c"write")?)?;
    s.set(c"readPreference", prefs.get(c"read")?)?;
    then(call(pw, c"hasPassword", &[])?, s, |s, a| {
        let prefs = s.get(c"preferences")?;
        let previous = s.get(c"readPreference")?.call(prefs, &[a[0]])?;
        s.get(c"writePreference")?.call(prefs, &[previous])?;
        then(
            call(s.get(c"password")?, c"setPassword", &[s.get(c"value")?])?,
            s,
            |s, _| then(auth(s, true)?, s, authorized),
        )
    })
}
fn authorized<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let body = fields(s, &[("ok", flag(s, true)?)])?;
    if s.get(c"op")?.is_string("set")? {
        body.set(c"set", flag(s, true)?)?;
    }
    body.set(c"authorization", a[0])?;
    reply(s, body)
}
fn execute(s: L<'_>) -> Result<L<'_>> {
    recover(async_result(s, || start(s))?, s, |s, a| {
        let err = call(ports(s)?, c"mapError", &[a[0]])?;
        s.get(c"next")?.call_plain(&[err])
    })
}
fn handler<'a>(p: L<'a>, d: L<'a>, op: &str, queue: L<'a>) -> Result<L<'a>> {
    let owner = fields(
        p,
        &[
            ("ports", p),
            ("deps", d),
            ("op", text(p, op)?),
            ("queue", queue),
        ],
    )?;
    function(owner, "powerHandler", 3, 3, |o, a| {
        let s = fields(
            o,
            &[
                ("ports", ports(o)?),
                ("deps", deps(o)?),
                ("op", o.get(c"op")?),
                ("req", a[0]),
                ("res", a[1]),
                ("next", a[2]),
            ],
        )?;
        let q = o.get(c"queue")?;
        if q.undefined()? {
            return execute(s);
        }
        let result = then(q.get(c"pending")?, s, |s, _| execute(s))?;
        q.set(c"pending", recover(result, s, |s, _| undef(s))?)?;
        Ok(result)
    })
}
#[napi]
pub fn host_power_routes_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let api = methods(
        p,
        &[
            ("readPowerSettings", 2, |p, a| read_settings(p, a[0], a[1])),
            ("createPowerSettingsHandler", 1, |p, a| {
                handler(p, a[0], "lid", undef(p)?)
            }),
            ("mountPowerWriteRoutes", 2, |p, a| {
                let queue = fields(p, &[("pending", resolved(undef(p)?)?)])?;
                for (method, path, op) in [
                    (c"post", "/api/settings/power", "lid"),
                    (c"post", "/api/settings/power/auto-unlock", "auto"),
                    (c"post", "/api/settings/power/unlock-password", "set"),
                    (c"delete", "/api/settings/power/unlock-password", "clear"),
                    (
                        c"post",
                        "/api/settings/power/unlock-password/authorize",
                        "authorize",
                    ),
                ] {
                    call(
                        a[0],
                        method,
                        &[text(p, path)?, handler(p, a[1], op, queue)?],
                    )?;
                }
                undef(p)
            }),
        ],
    )?;
    for key in [
        c"createPowerPreferences",
        c"getPowerPreferences",
        c"getUnlockPassword",
        c"getUnlockProbe",
    ] {
        api.set(key, p.get(key)?)?;
    }
    Ok(api.raw())
}

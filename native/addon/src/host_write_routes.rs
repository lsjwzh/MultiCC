//! Host settings policy and synchronous compensation, with live N-API identities.
//! Express, injected env writers and tunnel/OS services remain host ports; remove
//! these ports when their native owners can compose directly with the gateway.
use crate::event_push_ports::util::*;
use napi_derive::napi;
const LOCAL: &str = "仅可在本机修改";
const PROVIDERS: &[&str] = &["phddns", "tailscale", "natapp", "cpolar", "sakurafrp"];
const LIMITS: &[(&str, f64, f64)] = &[
    ("intervalSec", 10., 2147483.),
    ("failThreshold", 1., 100.),
    ("restartCooldownSec", 0., 86400.),
    ("maxRestartsPerHour", 1., 100.),
    ("funnelPort", 1., 65535.),
];
fn safe(v: L<'_>, max: f64, empty: bool) -> Result<bool> {
    Ok(v.kind()? == sys::ValueType::napi_string
        && (empty || v.truthy()?)
        && v.get(c"length")?.number()? <= max
        && !matches(v, "[\\r\\n\\0]")?)
}
fn url(v: L<'_>) -> Result<bool> {
    if !safe(v, 2048., true)? {
        return Ok(false);
    }
    if v.is_string("")? {
        return Ok(true);
    }
    Ok(v.catch(|| {
        let u = v.global()?.get(c"URL")?.construct(&[v])?;
        Ok(
            (u.get(c"protocol")?.is_string("http:")? || u.get(c"protocol")?.is_string("https:")?)
                && u.get(c"hostname")?.truthy()?,
        )
    })?
    .unwrap_or(false))
}
fn port(v: L<'_>) -> Result<bool> {
    Ok(integer(v)? && v.number()? >= 1. && v.number()? <= 65535.)
}
fn invalid<'a>(v: L<'a>, message: &str) -> Result<L<'a>> {
    let e = error_value(v, message)?;
    e.set(c"code", text(v, "INVALID_TUNNEL_SETTING")?)?;
    Err(e.throw_error())
}
fn normalize(body: L<'_>) -> Result<L<'_>> {
    let b = if body.truthy()? && object(body)? {
        body
    } else {
        obj(body)?
    };
    let out = obj(b)?;
    for (i, name) in PROVIDERS.iter().enumerate() {
        let v = b.get_key(text(b, name)?)?;
        if !v.truthy()? || !object(v)? {
            continue;
        }
        let n = obj(b)?;
        for key in [c"enabled", c"monitorOnly"] {
            if v.get(key)?.kind()? == sys::ValueType::napi_boolean {
                n.set(key, v.get(key)?)?;
            }
        }
        if v.get(c"url")?.kind()? == sys::ValueType::napi_string {
            let value = call(v.get(c"url")?, c"trim", &[])?;
            if i >= 2 && !url(value)? {
                return invalid(b, &format!("{name}.url must be an http(s) URL"));
            }
            n.set(c"url", value)?;
        }
        if i >= 2 {
            if v.get(c"authtoken")?.kind()? == sys::ValueType::napi_string {
                let value = call(v.get(c"authtoken")?, c"trim", &[])?;
                if !safe(value, 4096., true)? {
                    return invalid(b, &format!("{name}.authtoken is invalid"));
                }
                n.set(c"authtoken", value)?;
            }
            if own(v, text(b, "port")?)? {
                if !port(v.get(c"port")?)? {
                    return invalid(
                        b,
                        &format!("{name}.port must be an integer between 1 and 65535"),
                    );
                }
                n.set(c"port", v.get(c"port")?)?;
            }
            if v.get(c"startCmd")?.kind()? == sys::ValueType::napi_string {
                let value = call(v.get(c"startCmd")?, c"trim", &[])?;
                if !safe(value, 4096., false)? {
                    return invalid(b, &format!("{name}.startCmd is invalid"));
                }
                n.set(c"startCmd", value)?;
            }
        }
        out.set_key(text(b, name)?, n)?;
    }
    for &(key, min, max) in &LIMITS[..4] {
        let k = text(b, key)?;
        if !own(b, k)? {
            continue;
        }
        let v = b.get_key(k)?;
        if !integer(v)? || v.number()? < min || v.number()? > max {
            return invalid(
                b,
                &format!("{key} must be an integer between {min} and {max}"),
            );
        }
        out.set_key(k, v)?;
    }
    Ok(out)
}
fn public(b: L<'_>, enabled: bool) -> Result<bool> {
    let b = with_default(b, obj(b)?)?;
    if !enabled && b.nullish()? {
        return Err(b.type_error("Cannot read properties of null (reading 'phddns')"));
    }
    let b = if enabled {
        or(b.optional(c"config")?, obj(b)?)?
    } else {
        b
    };
    for name in PROVIDERS {
        let v = b.get_key(text(b, name)?)?;
        if v.truthy()?
            && (v.get(c"enabled")?.truthy()?
                || (enabled && *name == "tailscale" && v.get(c"funnel")?.truthy()?))
        {
            return Ok(true);
        }
    }
    Ok(false)
}
fn snapshot<'a>(d: L<'a>, ks: L<'a>) -> Result<L<'a>> {
    let current = call(d, c"readEnvFile", &[])?;
    let out = obj(d)?;
    ks.for_each(|k| {
        out.set_key(
            k,
            if own(current, k)? {
                current.get_key(k)?
            } else {
                null(d)?
            },
        )
    })?;
    Ok(out)
}
fn report(d: L<'_>, stage: &str, category: &str) -> Result<()> {
    d.catch(|| call(d, c"reportFailure", &[text(d, stage)?, text(d, category)?]))?;
    Ok(())
}
fn persist<'a>(
    d: L<'a>,
    updates: L<'a>,
    apply: L<'a>,
    rollback: L<'a>,
    stage: L<'a>,
) -> Result<L<'a>> {
    let before = snapshot(d, keys(updates)?)?;
    call(d, c"writeEnvFile", &[updates])?;
    if let Err(e) = apply.call_plain(&[]) {
        let original = caught_value(d, e)?;
        let mut failed = false;
        if d.catch(|| call(d, c"writeEnvFile", &[before]))?.is_none() {
            failed = true;
            report(
                d,
                &format!("{}_persistence_rollback", s(stage)?),
                "compensation_failed",
            )?;
        }
        if d.catch(|| rollback.call_plain(&[]))?.is_none() {
            failed = true;
            report(
                d,
                &format!("{}_runtime_rollback", s(stage)?),
                "compensation_failed",
            )?;
        }
        if failed {
            original.set(
                c"rollbackError",
                error_value(d, &format!("{} compensation failed", s(stage)?))?,
            )?;
        }
        return Err(original.throw_error());
    }
    undef(d)
}
fn deps(s: L<'_>) -> Result<L<'_>> {
    s.get(c"deps")
}
fn body(s: L<'_>) -> Result<L<'_>> {
    or(s.get(c"req")?.get(c"body")?, obj(s)?)
}
fn reply<'a>(s: L<'a>, b: L<'a>) -> Result<L<'a>> {
    send(s.get(c"res")?, None, b)
}
fn fail<'a>(s: L<'a>, message: &str, with_ok: bool) -> Result<L<'a>> {
    let b = if with_ok {
        fields(
            s,
            &[("ok", flag(s, false)?), ("message", text(s, message)?)],
        )?
    } else {
        fields(s, &[("error", text(s, message)?)])?
    };
    send(s.get(c"res")?, Some(400), b)
}
fn local(s: L<'_>, message: &str) -> Result<bool> {
    if call(deps(s)?, c"isLocalRequest", &[s.get(c"req")?])?.truthy()? {
        return Ok(true);
    }
    error(s.get(c"res")?, 403, message, false)?;
    Ok(false)
}
fn transaction<'a>(
    s: L<'a>,
    updates: L<'a>,
    previous: L<'a>,
    target: &str,
    stage: &str,
) -> Result<()> {
    let state = fields(
        s,
        &[
            ("deps", deps(s)?),
            ("updates", updates),
            ("previous", previous),
            ("target", text(s, target)?),
        ],
    )?;
    let apply = function(state, "apply", 0, 0, |s, _| set_live(s, false))?;
    let rollback = function(state, "rollback", 0, 0, |s, _| set_live(s, true))?;
    persist(deps(s)?, updates, apply, rollback, text(s, stage)?)?;
    Ok(())
}
fn set_live(s: L<'_>, rollback: bool) -> Result<L<'_>> {
    let d = deps(s)?;
    let target = s.get(c"target")?;
    let value = if rollback {
        s.get(c"previous")?
    } else {
        s.get(c"updates")?
    };
    if target.is_string("notify")? {
        call(d.get(c"push")?, c"applyEnvUpdates", &[value])
    } else if target.is_string("token")? {
        call(
            d,
            c"setAccessToken",
            &[if rollback {
                value
            } else {
                value.get(c"ACCESS_TOKEN")?
            }],
        )
    } else {
        call(
            d.get(c"taskAttributionMode")?,
            c"set",
            &[if rollback {
                value
            } else {
                s.get(c"req")?.get(c"body")?.optional(c"mode")?
            }],
        )
    }
}
fn start(s: L<'_>) -> Result<L<'_>> {
    let d = deps(s)?;
    let op = s.get(c"op")?;
    if op.is_string("notify")? {
        let current = spread(d.get(c"push")?.get(c"cfg")?)?;
        let updates = call(
            root(s)?.get(c"addon")?,
            c"resolveNotifySettingsUpdates",
            &[body(s)?, current],
        )?;
        let mut valid = true;
        values(updates)?.for_each_while(|v| {
            valid = url(v)?;
            Ok(valid)
        })?;
        if !valid {
            return fail(
                s,
                "notification URL must be http(s) and at most 2048 characters",
                false,
            );
        }
        if length(keys(updates)?)? > 0 {
            transaction(s, updates, current, "notify", "notify_settings")?;
        }
        return reply(s, fields(s, &[("ok", flag(s, true)?)])?);
    }
    if op.is_string("tunnel")? {
        let b = body(s)?;
        if public(b, false)? && !call(d, c"getAccessToken", &[])?.truthy()? {
            return fail(s, "开启外网访问前必须先设置 ACCESS_TOKEN", false);
        }
        let update = match normalize(b) {
            Ok(v) => v,
            Err(e) => {
                let e = caught_value(s, e)?;
                if e.optional(c"code")?.is_string("INVALID_TUNNEL_SETTING")? {
                    return send(
                        s.get(c"res")?,
                        Some(400),
                        fields(s, &[("error", e.get(c"message")?)])?,
                    );
                }
                return Err(e.throw_error());
            }
        };
        let config = call(d.get(c"tunnel")?, c"applyConfig", &[update])?;
        return reply(s, fields(s, &[("ok", flag(s, true)?), ("config", config)])?);
    }
    if op.is_string("restart")? {
        return then(
            call(
                d.get(c"tunnel")?,
                c"restartNow",
                &[s.get(c"req")?.get(c"params")?.get(c"provider")?],
            )?,
            s,
            |s, a| {
                let r = a[0];
                if r.truthy()? && r.get(c"ok")?.truthy()? {
                    return reply(s, r);
                }
                let unknown = r.truthy()? && r.get(c"error")?.is_string("unknown provider")?;
                let b = fields(
                    s,
                    &[
                        ("ok", flag(s, false)?),
                        (
                            "error",
                            text(
                                s,
                                if unknown {
                                    "unknown provider"
                                } else {
                                    "tunnel_restart_failed"
                                },
                            )?,
                        ),
                    ],
                )?;
                if r.truthy()?
                    && r.get(c"message")?.kind()? == sys::ValueType::napi_string
                    && r.get(c"message")?.truthy()?
                {
                    b.set(c"message", r.get(c"message")?)?;
                }
                send(s.get(c"res")?, Some(400), b)
            },
        );
    }
    if op.is_string("sakura")? {
        let b = body(s)?;
        let domain = if b.get(c"boundDomain")?.kind()? == sys::ValueType::napi_string {
            b.get(c"boundDomain")?
        } else {
            text(s, "")?
        };
        return then(
            call(
                d.get(c"tunnel")?,
                c"sakuraApplyPublicUrl",
                &[fields(s, &[("boundDomain", domain)])?],
            )?,
            s,
            |s, a| {
                let r = a[0];
                if r.truthy()? && r.get(c"ok")?.truthy()? {
                    return reply(s, r);
                }
                send(
                    s.get(c"res")?,
                    Some(400),
                    fields(
                        s,
                        &[
                            ("ok", flag(s, false)?),
                            (
                                "reason",
                                or(
                                    if r.truthy()? { r.get(c"reason")? } else { r },
                                    text(s, "underivable")?,
                                )?,
                            ),
                            (
                                "message",
                                or(
                                    if r.truthy()? { r.get(c"message")? } else { r },
                                    text(s, "")?,
                                )?,
                            ),
                        ],
                    )?,
                )
            },
        );
    }
    if op.is_string("funnel")? {
        let b = body(s)?;
        if b.get(c"on")?.kind()? != sys::ValueType::napi_boolean {
            return fail(s, "on must be a boolean", true);
        }
        let on = b.get(c"on")?;
        if on.truthy()? && !call(d, c"getAccessToken", &[])?.truthy()? {
            return fail(s, "开启公网 Funnel 前必须先设置 ACCESS_TOKEN", false);
        }
        let port_value = if own(b, text(s, "port")?)? {
            num(s, b.get(c"port")?.explicit_number()?)?
        } else {
            num(s, 3000.)?
        };
        if !port(port_value)? {
            return fail(s, "port must be an integer between 1 and 65535", true);
        }
        return then(
            call(d.get(c"tunnel")?, c"setFunnel", &[on, port_value])?,
            s,
            |s, a| {
                if !a[0].truthy()? || !a[0].get(c"ok")?.truthy()? {
                    return fail(s, "Funnel 操作失败", true);
                }
                s.set(c"result", a[0])?;
                let probe =
                    async_result(s, || call(deps(s)?.get(c"tunnel")?, c"funnelStatus", &[]))?;
                let probe = recover(probe, s, |s, _| {
                    report(deps(s)?, "funnel_status_probe", "status_unavailable")?;
                    text(s, "")
                })?;
                then(probe, s, |s, a| {
                    reply(s, copy(s.get(c"result")?, &[("status", a[0])])?)
                })
            },
        );
    }
    if op.is_string("token")? {
        let raw = s.get(c"raw")?;
        let token = call(raw, c"trim", &[])?;
        if !token.truthy()?
            && (call(d, c"getAllowRemote", &[])?.truthy()?
                || public(call(d.get(c"tunnel")?, c"getStatus", &[])?, true)?)
        {
            return fail(
                s,
                "当前已允许远程/公网访问，请先关闭外网入口再清空 ACCESS_TOKEN",
                false,
            );
        }
        let previous = call(d, c"getAccessToken", &[])?;
        transaction(
            s,
            fields(s, &[("ACCESS_TOKEN", token)])?,
            previous,
            "token",
            "access_token",
        )?;
        call(
            d,
            c"log",
            &[text(
                s,
                if token.truthy()? {
                    "[multicc/auth] ACCESS_TOKEN updated via localhost UI"
                } else {
                    "[multicc/auth] ACCESS_TOKEN cleared via localhost UI"
                },
            )?],
        )?;
        return reply(
            s,
            fields(
                s,
                &[
                    ("ok", flag(s, true)?),
                    ("hasToken", flag(s, token.truthy()?)?),
                ],
            )?,
        );
    }
    // Attribution deliberately retains the legacy read/set and rollback ordering.
    let raw = s.get(c"req")?.get(c"body")?.optional(c"mode")?;
    let normalized = call(
        call(string(coalesce(raw, text(s, "")?)?)?, c"trim", &[])?,
        c"toLowerCase",
        &[],
    )?;
    let state = fields(
        s,
        &[
            ("deps", d),
            (
                "updates",
                fields(s, &[("MULTICC_TASK_ATTRIBUTION_MODE", normalized)])?,
            ),
            ("previous", s.get(c"previous")?),
            ("target", text(s, "mode")?),
            ("req", s.get(c"req")?),
        ],
    )?;
    persist(
        d,
        state.get(c"updates")?,
        function(state, "apply", 0, 0, |s, _| set_live(s, false))?,
        function(state, "rollback", 0, 0, |s, _| set_live(s, true))?,
        text(s, "task_attribution")?,
    )?;
    reply(
        s,
        fields(
            s,
            &[
                ("ok", flag(s, true)?),
                ("mode", call(d.get(c"taskAttributionMode")?, c"get", &[])?),
            ],
        )?,
    )
}
fn async_start(s: L<'_>) -> Result<L<'_>> {
    match start(s) {
        Ok(v) => recover(v, s, |s, a| s.get(c"next")?.call_plain(&[a[0]])),
        Err(e) => {
            let e = caught_value(s, e)?;
            s.get(c"next")?.call_plain(&[e])
        }
    }
}
fn handler<'a>(p: L<'a>, d: L<'a>, op: &str) -> Result<L<'a>> {
    let owner = fields(p, &[("ports", p), ("deps", d), ("op", text(p, op)?)])?;
    function(
        owner,
        "hostWriteHandler",
        if op == "mode" { 2 } else { 3 },
        3,
        |o, a| {
            let s = copy(o, &[("req", a[0]), ("res", a[1]), ("next", a[2])])?;
            let op = s.get(c"op")?;
            if op.is_string("sakura")? {
                return async_result(s, || {
                    if !local(s, LOCAL)? {
                        return undef(s);
                    }
                    async_start(s)
                });
            }
            if op.is_string("token")? {
                if !local(s, "访问密码仅可在本机 (localhost) 打开本页时修改")? {
                    return undef(s);
                }
                let b = a[0].get(c"body")?;
                let raw = if b.truthy()? { b.get(c"token")? } else { b };
                if raw.kind()? != sys::ValueType::napi_string
                    || contains(raw, text(s, "****")?)?
                    || !safe(raw, 4096., true)?
                {
                    return fail(s, "无有效改动", false);
                }
                s.set(c"raw", raw)?;
            }
            if op.is_string("mode")? {
                // Legacy requireLocal(deps, req) omitted res: preserve its denied-call
                // TypeError rather than silently changing this public failure contract.
                if !call(deps(s)?, c"isLocalRequest", &[a[0]])?.truthy()? {
                    return Err(
                        s.type_error("Cannot read properties of undefined (reading 'status')")
                    );
                }
                s.set(
                    c"previous",
                    call(deps(s)?.get(c"taskAttributionMode")?, c"get", &[])?,
                )?;
            }
            if op.is_string("restart")? || op.is_string("funnel")? {
                return async_result(s, || async_start(s));
            }
            match start(s) {
                Ok(v) => Ok(v),
                Err(e) => {
                    let e = caught_value(s, e)?;
                    if op.is_string("mode")? {
                        let status = or(e.optional(c"status")?, num(s, 500.)?)?;
                        call(
                            call(s.get(c"res")?, c"status", &[status])?,
                            c"json",
                            &[fields(
                                s,
                                &[
                                    ("error", or(e.optional(c"message")?, text(s, "failed")?)?),
                                    (
                                        "code",
                                        or(
                                            e.optional(c"code")?,
                                            text(s, "task_attribution_failed")?,
                                        )?,
                                    ),
                                ],
                            )?],
                        )
                    } else {
                        s.get(c"next")?.call_plain(&[e])
                    }
                }
            }
        },
    )
}
fn validate_deps(d: L<'_>) -> Result<L<'_>> {
    if !d.truthy()? || !object(d)? {
        return Err(d.type_error("host write route dependencies are required"));
    }
    for name in [
        "readEnvFile",
        "writeEnvFile",
        "getAccessToken",
        "setAccessToken",
        "getAllowRemote",
        "isLocalRequest",
    ] {
        if !callable(d.get_key(text(d, name)?)?)? {
            return Err(d.type_error(&format!("host write route dependency missing: {name}")));
        }
    }
    for (name, methods) in [
        ("push", &["applyEnvUpdates"][..]),
        (
            "tunnel",
            &[
                "getStatus",
                "applyConfig",
                "restartNow",
                "setFunnel",
                "funnelStatus",
            ][..],
        ),
        ("macosPower", &["isAvailable", "setLidSleepPrevention"][..]),
    ] {
        let v = d.get_key(text(d, name)?)?;
        if !v.truthy()? || !object(v)? {
            return Err(d.type_error(&format!("host write route service missing: {name}")));
        }
        for method in methods {
            if !callable(v.get_key(text(d, method)?)?)? {
                return Err(d.type_error(&format!(
                    "host write route service dependency missing: {name}.{method}"
                )));
            }
        }
    }
    let cfg = d.get(c"push")?.get(c"cfg")?;
    if !cfg.truthy()? || !object(cfg)? {
        return Err(d.type_error("host write route service dependency missing: push.cfg"));
    }
    copy(
        d,
        &[
            (
                "log",
                callable_default(d.get(c"log")?, function(d, "noop", 0, 0, |d, _| undef(d))?)?,
            ),
            (
                "reportFailure",
                callable_default(
                    d.get(c"reportFailure")?,
                    function(d, "noop", 0, 0, |d, _| undef(d))?,
                )?,
            ),
        ],
    )
}
#[napi]
pub fn host_write_routes_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let api = defaulted_methods(
        p,
        &[
            ("snapshotEnv", 2, 2, |_, a| snapshot(a[0], a[1])),
            ("persistThenApply", 4, 5, |p, a| {
                persist(a[0], a[1], a[2], a[3], with_default(a[4], text(p, "env")?)?)
            }),
            ("normalizeTunnelUpdate", 0, 1, |_, a| normalize(a[0])),
            ("validateSafeText", 1, 2, |p, a| {
                let opts = default_object(a[1])?;
                flag(
                    p,
                    safe(
                        a[0],
                        with_default(opts.get(c"maxLength")?, num(p, 4096.)?)?.number()?,
                        with_default(opts.get(c"allowEmpty")?, flag(p, true)?)?.truthy()?,
                    )?,
                )
            }),
            ("validateNotifyUrl", 1, 1, |p, a| flag(p, url(a[0])?)),
            ("validateFunnelPort", 1, 1, |p, a| flag(p, port(a[0])?)),
            ("publicTunnelRequested", 0, 1, |p, a| {
                flag(p, public(a[0], false)?)
            }),
            ("publicTunnelEnabled", 0, 1, |p, a| {
                flag(p, public(a[0], true)?)
            }),
            ("mountHostWriteRoutes", 2, 2, |p, a| {
                if !a[0].truthy()? || !callable(a[0].get(c"post")?)? {
                    return Err(p.type_error("Express app.post is required"));
                }
                let d = validate_deps(a[1])?;
                for (path, op) in [
                    ("/api/settings/notify", "notify"),
                    ("/api/settings/tunnel", "tunnel"),
                    ("/api/tunnel/restart/:provider", "restart"),
                    ("/api/tunnel/sakurafrp/public-url", "sakura"),
                    ("/api/tunnel/funnel", "funnel"),
                    ("/api/settings/access-token", "token"),
                ] {
                    call(a[0], c"post", &[text(p, path)?, handler(p, d, op)?])?;
                }
                call(p.get(c"power")?, c"mountPowerWriteRoutes", &[a[0], d])?;
                if d.get(c"taskAttributionMode")?.truthy()? {
                    call(
                        a[0],
                        c"post",
                        &[
                            text(p, "/api/settings/task-attribution")?,
                            handler(p, d, "mode")?,
                        ],
                    )?;
                }
                undef(p)
            }),
        ],
    )?;
    for (name, op) in [
        ("createNotifySettingsHandler", "notify"),
        ("createTunnelSettingsHandler", "tunnel"),
        ("createTunnelRestartHandler", "restart"),
        ("createTunnelSakurafrpPublicUrlHandler", "sakura"),
        ("createTunnelFunnelHandler", "funnel"),
        ("createAccessTokenHandler", "token"),
    ] {
        api.set_key(
            text(p, name)?,
            function(p, name, 1, 1, move |p, a| handler(p, a[0], op))?,
        )?;
    }
    api.set(
        c"createPowerSettingsHandler",
        p.get(c"power")?.get(c"createPowerSettingsHandler")?,
    )?;
    api.set(c"LOCAL_ONLY_MESSAGE", text(p, LOCAL)?)?;
    let limits = obj(p)?;
    for &(name, min, max) in LIMITS {
        limits.set_key(
            text(p, name)?,
            fields(p, &[("min", num(p, min)?), ("max", num(p, max)?)])?.freeze()?,
        )?;
    }
    api.set(c"TUNNEL_LIMITS", limits.freeze()?)?;
    Ok(api.raw())
}

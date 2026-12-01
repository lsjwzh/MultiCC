//! macOS privacy route policy, replies and restart coalescing. Injectable Node
//! process/timer handles remain transport ports until the native host owns IPC.
use crate::host_api::*;
use napi_derive::napi;
const DISK: &str = "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles";
fn d(s: L<'_>) -> Result<L<'_>> {
    s.get(c"deps")
}
fn mac(s: L<'_>) -> Result<bool> {
    d(s)?.get(c"platform")?.is_string("darwin")
}
fn local(s: L<'_>) -> Result<bool> {
    let a = s
        .get(c"req")?
        .optional(c"socket")?
        .optional(c"remoteAddress")?;
    Ok(a.is_string("::1")? || a.is_string("127.0.0.1")? || a.is_string("::ffff:127.0.0.1")?)
}
fn reply<'a>(s: L<'a>, code: Option<i32>, b: L<'a>) -> Result<L<'a>> {
    send(s.get(c"res")?, code, b)
}
fn fail<'a>(s: L<'a>, code: i32, e: L<'a>) -> Result<L<'a>> {
    reply(
        s,
        Some(code),
        fields(s, &[("ok", flag(s, false)?), ("error", e)])?,
    )
}
fn denied<'a>(s: L<'a>, message: &str) -> Result<Option<L<'a>>> {
    if !mac(s)? {
        return Ok(Some(fail(s, 400, text(s, "macOS only")?)?));
    }
    if !local(s)? {
        return Ok(Some(fail(s, 403, text(s, message)?)?));
    }
    Ok(None)
}
fn cache(s: L<'_>) -> Result<()> {
    call(
        s.get(c"res")?,
        c"set",
        &[text(s, "Cache-Control")?, text(s, "no-store")?],
    )?;
    Ok(())
}
fn inactive(s: L<'_>) -> Result<L<'_>> {
    reply(
        s,
        None,
        fields(
            s,
            &[("ok", flag(s, true)?), ("applicable", flag(s, false)?)],
        )?,
    )
}
fn exec<'a>(s: L<'a>, file: L<'a>, args: L<'a>, timeout: f64) -> Result<L<'a>> {
    let o = fields(
        s,
        &[
            ("deps", d(s)?),
            ("file", file),
            ("args", args),
            ("timeout", num(s, timeout)?),
        ],
    )?;
    s.global()?
        .get(c"Promise")?
        .construct(&[function(o, "execute", 2, 2, |o, a| {
            let cb = function(a[0], "complete", 3, 3, |r, a| {
                r.call_plain(&[fields(
                    r,
                    &[("error", a[0]), ("stdout", a[1]), ("stderr", a[2])],
                )?])
            })?;
            d(o)?.get(c"run")?.call_plain(&[
                o.get(c"file")?,
                o.get(c"args")?,
                fields(
                    o,
                    &[
                        ("timeout", o.get(c"timeout")?),
                        ("encoding", text(o, "utf8")?),
                    ],
                )?,
                cb,
            ])?;
            undef(o)
        })?])
}
fn args<'a>(s: L<'a>, values: &[L<'a>]) -> Result<L<'a>> {
    let a = array(s)?;
    for v in values {
        call(a, c"push", &[*v])?;
    }
    Ok(a)
}
fn parsed(r: L<'_>) -> Result<L<'_>> {
    if r.get(c"error")?.truthy()? {
        return null(r);
    }
    Ok(r.catch(|| json_call(r, c"parse", r.get(c"stdout")?))?
        .unwrap_or(null(r)?))
}
fn status(s: L<'_>, timeout: f64) -> Result<L<'_>> {
    then(
        exec(
            s,
            d(s)?.get(c"agentBin")?,
            args(s, &[text(s, "status")?])?,
            timeout,
        )?,
        s,
        |s, a| {
            let r = parsed(a[0])?;
            if r.optional(c"ok")?.equals(flag(s, true)?)?
                && r.optional(c"accessibility")?.kind()? == sys::ValueType::napi_boolean
                && r.optional(c"screenRecording")?.kind()? == sys::ValueType::napi_boolean
            {
                Ok(r)
            } else {
                null(s)
            }
        },
    )
}
fn permission_reply<'a>(s: L<'a>, r: L<'a>) -> Result<L<'a>> {
    let is_local = local(s)?;
    let base = fields(
        s,
        &[
            ("applicable", flag(s, true)?),
            ("local", flag(s, is_local)?),
        ],
    )?;
    if is_local {
        base.set(c"agentApp", d(s)?.get(c"resolveAgentApp")?.call_plain(&[])?)?;
    }
    let b = fields(s, &[("ok", flag(s, r.truthy()?)?)])?;
    b.spread_from(base)?;
    if !r.truthy()? {
        b.set(c"error", text(s, "agent-unavailable")?)?;
        return Ok(b);
    }
    let taps = r.optional(c"escTaps")?;
    let h = taps.optional(c"hid")?.optional(c"enabled")?;
    let t = taps.optional(c"session")?.optional(c"enabled")?;
    let enabled = if h.equals(flag(s, true)?)? || t.equals(flag(s, true)?)? {
        flag(s, true)?
    } else if h.equals(flag(s, false)?)? && t.equals(flag(s, false)?)? {
        flag(s, false)?
    } else {
        null(s)?
    };
    b.set(c"accessibility", r.get(c"accessibility")?)?;
    b.set(c"screenRecording", r.get(c"screenRecording")?)?;
    let listen = r.get(c"listenAccess")?;
    b.set(
        c"listenAccess",
        if listen.kind()? == sys::ValueType::napi_boolean {
            listen
        } else {
            null(s)?
        },
    )?;
    b.set(c"escMonitorEnabled", enabled)?;
    Ok(b)
}
fn permissions(s: L<'_>) -> Result<L<'_>> {
    cache(s)?;
    if !mac(s)? {
        return inactive(s);
    }
    then(status(s, 3000.0)?, s, |s, a| {
        reply(s, None, permission_reply(s, a[0])?)
    })
}
fn poll(s: L<'_>) -> Result<L<'_>> {
    then(status(s, 1000.0)?, s, |s, a| {
        if a[0].truthy()? {
            return fields(s, &[("result", a[0])]);
        }
        let n = s.get(c"attempt")?.number()?;
        if n >= 5.0 {
            return fields(
                s,
                &[(
                    "error",
                    text(
                        s,
                        "Agent restarted but is not responding yet; re-check shortly.",
                    )?,
                )],
            );
        }
        s.set(c"attempt", num(s, n + 1.0)?)?;
        then(
            d(s)?.get(c"delay")?.call_plain(&[num(s, 250.0)?])?,
            s,
            |s, _| poll(s),
        )
    })
}
fn restart(s: L<'_>) -> Result<L<'_>> {
    if let Some(r) = denied(s, "请在这台 Mac 上重启 Agent。")? {
        return Ok(r);
    }
    let uid = d(s)?.get(c"uid")?;
    if !call(s.global()?.get(c"Number")?, c"isInteger", &[uid])?.truthy()? || uid.number()? < 0.0 {
        return fail(s, 503, text(s, "Agent user unavailable")?);
    }
    let o = s.get(c"owner")?;
    if !o.get(c"restarting")?.truthy()? {
        let work = async_result(s, || {
            then(
                exec(
                    s,
                    text(s, "/bin/launchctl")?,
                    args(
                        s,
                        &[
                            text(s, "kickstart")?,
                            text(s, "-k")?,
                            text(s, &format!("gui/{}/com.multicc.agent", fold_string(uid)?))?,
                        ],
                    )?,
                    5000.0,
                )?,
                s,
                |s, a| {
                    let e = a[0].get(c"error")?;
                    if e.truthy()? {
                        return fields(s, &[("error", e.get(c"message")?)]);
                    }
                    s.set(c"attempt", num(s, 0.0)?)?;
                    poll(s)
                },
            )
        })?;
        let work = call(
            work,
            c"finally",
            &[function(o, "clearRestart", 0, 0, |o, _| {
                o.set(c"restarting", null(o)?)?;
                undef(o)
            })?],
        )?;
        o.set(c"restarting", work)?;
    }
    then(o.get(c"restarting")?, s, |s, a| {
        let e = a[0].get(c"error")?;
        if e.truthy()? {
            fail(s, 503, e)
        } else {
            reply(s, None, permission_reply(s, a[0].get(c"result")?)?)
        }
    })
}
fn install(s: L<'_>) -> Result<L<'_>> {
    cache(s)?;
    if !mac(s)? {
        return inactive(s);
    }
    // Catch only the old synchronous try block, including response serialization.
    let result = (|| {
        let p = d(s)?.get(c"agentProvisioner")?.call_plain(&[])?;
        let seen = call(p, c"inspect", &[])?;
        let b = fields(
            s,
            &[
                ("ok", flag(s, true)?),
                ("applicable", flag(s, true)?),
                ("local", flag(s, local(s)?)?),
            ],
        )?;
        b.spread_from(seen)?;
        b.set(c"plan", call(p, c"plan", &[])?)?;
        let last = call(p, c"getStatus", &[])?;
        b.set(c"last", if last.truthy()? { last } else { null(s)? })?;
        reply(s, None, b)
    })();
    match result {
        Ok(v) => Ok(v),
        Err(e) => {
            let cause = match s.exception_value()? {
                Some(v) => v,
                None => error_value(s, &e.reason)?,
            };
            fail(s, 500, cause.get(c"message")?)
        }
    }
}
fn replace(s: L<'_>) -> Result<L<'_>> {
    if let Some(r) = denied(s, "请在这台 Mac 上替换 Agent。")? {
        return Ok(r);
    }
    let p = d(s)?.get(c"agentProvisioner")?.call_plain(&[])?;
    let plan = call(p, c"plan", &[])?;
    if !plan.get(c"reason")?.is_string("other-owner")? {
        return reply(
            s,
            Some(409),
            fields(
                s,
                &[
                    ("ok", flag(s, false)?),
                    ("error", text(s, "nothing to replace")?),
                    ("reason", plan.get(c"reason")?),
                ],
            )?,
        );
    }
    then(
        call(p, c"ensure", &[fields(s, &[("replace", flag(s, true)?)])?])?,
        s,
        |s, a| {
            let ok = a[0].get(c"ok")?.truthy()?;
            let b = fields(s, &[])?;
            b.spread_from(a[0])?;
            b.set(c"ok", flag(s, ok)?)?;
            reply(s, Some(if ok { 200 } else { 500 }), b)
        },
    )
}
fn opened(s: L<'_>, disk: bool) -> Result<L<'_>> {
    let b = fields(s, &[("ok", flag(s, true)?), ("status", text(s, "opened")?)])?;
    if disk {
        b.set(c"url", text(s, DISK)?)?;
    }
    reply(s, None, b)
}
fn open_pane(s: L<'_>) -> Result<L<'_>> {
    then(
        exec(
            s,
            text(s, "/usr/bin/open")?,
            args(s, &[s.get(c"url")?])?,
            10000.0,
        )?,
        s,
        |s, a| {
            let e = a[0].get(c"error")?;
            if e.truthy()? {
                fail(s, 500, e.get(c"message")?)
            } else {
                opened(s, false)
            }
        },
    )
}
fn open_permission(s: L<'_>) -> Result<L<'_>> {
    if let Some(r) = denied(s, "请在这台 Mac 上打开权限设置。")? {
        return Ok(r);
    }
    let permission = s.get(c"req")?.get(c"body")?.optional(c"permission")?;
    let urls = s.get(c"owner")?.get(c"urls")?;
    if !call(
        s.global()?
            .get(c"Object")?
            .get(c"prototype")?
            .get(c"hasOwnProperty")?,
        c"call",
        &[urls, permission],
    )?
    .truthy()?
    {
        return fail(s, 400, text(s, "unknown permission")?);
    }
    s.set(c"url", urls.get_key(permission)?)?;
    if permission.is_string("listenAccess")? {
        return open_pane(s);
    }
    let payload = json_call(
        s,
        c"stringify",
        fields(
            s,
            &[
                ("op", text(s, "request-permissions")?),
                ("permission", permission),
            ],
        )?,
    )?;
    then(
        exec(
            s,
            d(s)?.get(c"agentBin")?,
            args(s, &[text(s, "call")?, payload])?,
            10000.0,
        )?,
        s,
        |s, a| {
            if !parsed(a[0])?.optional(c"ok")?.equals(flag(s, true)?)? {
                return fail(s,503,text(s,"Agent permission request failed; check that Agent is running and up to date.")?);
            }
            open_pane(s)
        },
    )
}
fn target(s: L<'_>) -> Result<L<'_>> {
    let b = fields(
        s,
        &[
            ("ok", flag(s, true)?),
            ("platform", d(s)?.get(c"platform")?),
            ("applicable", flag(s, mac(s)?)?),
        ],
    )?;
    if !mac(s)? {
        b.set(c"target", null(s)?)?;
    } else {
        let t = d(s)?.get(c"permissionTargets")?.call_plain(&[])?;
        let selected = if t.get(c"service")?.truthy()? {
            t.get(c"execPath")?
        } else {
            let app = t.get(c"appBundle")?;
            if app.truthy()? {
                app
            } else {
                t.get(c"execPath")?
            }
        };
        b.set(c"target", selected)?;
        b.set(c"translocated", flag(s, t.get(c"translocated")?.truthy()?)?)?;
        b.set(c"url", text(s, DISK)?)?;
    }
    reply(s, None, b)
}
fn open_disk(s: L<'_>) -> Result<L<'_>> {
    if !mac(s)? {
        return reply(
            s,
            Some(400),
            fields(
                s,
                &[
                    ("ok", flag(s, false)?),
                    ("code", text(s, "NOT_APPLICABLE")?),
                    ("error", text(s, "完全磁盘访问权限是 macOS 专有设置。")?),
                ],
            )?,
        );
    }
    then(
        exec(
            s,
            text(s, "/usr/bin/open")?,
            args(s, &[text(s, DISK)?])?,
            10000.0,
        )?,
        s,
        |s, a| {
            let e = a[0].get(c"error")?;
            if e.truthy()? {
                let stderr = a[0].get(c"stderr")?;
                let t = call(
                    text(
                        s,
                        &format!(
                            "{} {}",
                            fold_string(e.get(c"message")?)?,
                            if stderr.truthy()? {
                                fold_string(stderr)?
                            } else {
                                String::new()
                            }
                        ),
                    )?,
                    c"trim",
                    &[],
                )?;
                call(
                    d(s)?.get(c"log")?,
                    c"warn",
                    &[text(
                        s,
                        &format!(
                            "[multicc] macos-privacy: opening the Full Disk Access pane failed: {}",
                            fold_string(t)?
                        ),
                    )?],
                )?;
                return reply(
                    s,
                    Some(500),
                    fields(
                        s,
                        &[
                            ("ok", flag(s, false)?),
                            ("error", t),
                            ("url", text(s, DISK)?),
                        ],
                    )?,
                );
            }
            opened(s, true)
        },
    )
}
#[napi]
pub fn macos_privacy_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let urls = fields(
        p,
        &[
            (
                "accessibility",
                text(
                    p,
                    "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility",
                )?,
            ),
            (
                "screenRecording",
                text(
                    p,
                    "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture",
                )?,
            ),
            (
                "listenAccess",
                text(
                    p,
                    "x-apple.systempreferences:com.apple.preference.security?Privacy_ListenEvent",
                )?,
            ),
        ],
    )?;
    call(p.global()?.get(c"Object")?, c"freeze", &[urls])?;
    let owner = fields(p, &[("ports", p), ("urls", urls)])?;
    let api = defaulted_methods(
        owner,
        &[("createMacosPrivacyRoutes", 0, 1, |o, a| {
            let options = default_object(a[0])?;
            let p = o.get(c"ports")?;
            let deps = fields(p, &[])?;
            for key in [
                c"platform",
                c"run",
                c"log",
                c"permissionTargets",
                c"agentBin",
                c"uid",
                c"delay",
                c"agentProvisioner",
                c"resolveAgentApp",
            ] {
                let selected = options.get(key)?;
                deps.set(
                    key,
                    if selected.undefined()? {
                        p.get(key)?
                    } else {
                        selected
                    },
                )?;
            }
            let o = fields(
                p,
                &[
                    ("ports", p),
                    ("deps", deps),
                    ("urls", o.get(c"urls")?),
                    ("restarting", null(p)?),
                ],
            )?;
            if deps.get(c"agentProvisioner")?.undefined()? {
                deps.set(
                    c"agentProvisioner",
                    function(o, "agentProvisioner", 0, 0, |o, _| {
                        o.get(c"ports")?
                            .get(c"provision")?
                            .call_plain(&[d(o)?.get(c"log")?])
                    })?,
                )?;
            }
            if deps.get(c"resolveAgentApp")?.undefined()? {
                deps.set(
                    c"resolveAgentApp",
                    function(o, "resolveAgentApp", 0, 0, |o, _| {
                        Ok(o.catch(|| {
                            let binary = o
                                .get(c"ports")?
                                .get(c"realpath")?
                                .call_plain(&[d(o)?.get(c"agentBin")?])?;
                            if fold_string(binary)?.ends_with(".app/Contents/MacOS/MultiCCAgent") {
                                o.get(c"ports")?
                                    .get(c"resolve")?
                                    .call_plain(&[binary, text(o, "../../..")?])
                            } else {
                                null(o)
                            }
                        })?
                        .unwrap_or(null(o)?))
                    })?,
                )?;
            }
            let handlers = fields(p, &[])?;
            for (name, action) in [
                (
                    "targetHandler",
                    target as for<'a> fn(L<'a>) -> Result<L<'a>>,
                ),
                ("openHandler", open_disk),
                ("agentPermissionsHandler", permissions),
                ("openAgentPermissionHandler", open_permission),
                ("restartAgentPermissionHandler", restart),
                ("agentInstallHandler", install),
                ("agentReplaceHandler", replace),
            ] {
                handlers.define_key(
                    text(o, name)?,
                    function(o, name, 2, 2, move |o, a| {
                        let s = fields(
                            o,
                            &[("owner", o), ("deps", d(o)?), ("req", a[0]), ("res", a[1])],
                        )?;
                        if name == "agentInstallHandler" {
                            action(s)
                        } else {
                            async_result(s, || action(s))
                        }
                    })?,
                )?;
            }
            let mount = function(handlers, "mountRoutes", 1, 1, |h, a| {
                for (method, path, key) in [
                    (c"get", "/api/system/disk-access", c"targetHandler"),
                    (c"post", "/api/system/disk-access/open", c"openHandler"),
                    (
                        c"get",
                        "/api/system/agent-permissions",
                        c"agentPermissionsHandler",
                    ),
                    (
                        c"post",
                        "/api/system/agent-permissions/open",
                        c"openAgentPermissionHandler",
                    ),
                    (
                        c"post",
                        "/api/system/agent-permissions/restart",
                        c"restartAgentPermissionHandler",
                    ),
                    (c"get", "/api/system/agent-install", c"agentInstallHandler"),
                    (
                        c"post",
                        "/api/system/agent-install/replace",
                        c"agentReplaceHandler",
                    ),
                ] {
                    call(a[0], method, &[text(h, path)?, h.get(key)?])?;
                }
                undef(h)
            })?;
            let out = fields(o, &[("mountRoutes", mount)])?;
            out.spread_from(handlers)?;
            Ok(out)
        })],
    )?;
    api.set(c"FULL_DISK_ACCESS_URL", text(p, DISK)?)?;
    api.set(c"AGENT_PERMISSION_URLS", urls)?;
    Ok(api.raw())
}

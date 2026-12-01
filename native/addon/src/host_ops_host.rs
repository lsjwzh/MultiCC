//! Host operation composition and dispatch. Live N-API values preserve UTF-16,
//! callback identity, duplicate headers and the first Promise settlement.
use crate::{
    captured_response::{drive, finish, thrown},
    event_push_ports::util::*,
    host_read_routes,
};
use napi_derive::napi;
const PATH: &str = "/api/__host/host-ops";
const OPS: &[(&str, &str, &str, &[&str])] = &[
    ("restart", "POST", "/api/restart", &[]),
    ("desktop-shutdown", "POST", "/api/desktop-shutdown", &[]),
    ("update-status", "GET", "/api/update/status", &[]),
    ("update", "POST", "/api/update", &[]),
    (
        "developer-tools-status",
        "GET",
        "/api/system/developer-tools",
        &[],
    ),
    (
        "developer-tools-install",
        "POST",
        "/api/system/developer-tools/install",
        &[],
    ),
    (
        "developer-tools-install-git-status",
        "GET",
        "/api/system/developer-tools/install-git",
        &[],
    ),
    (
        "developer-tools-install-git",
        "POST",
        "/api/system/developer-tools/install-git",
        &[],
    ),
    ("disk-access", "GET", "/api/system/disk-access", &[]),
    (
        "disk-access-open",
        "POST",
        "/api/system/disk-access/open",
        &[],
    ),
    (
        "agent-permissions",
        "GET",
        "/api/system/agent-permissions",
        &[],
    ),
    (
        "agent-permissions-open",
        "POST",
        "/api/system/agent-permissions/open",
        &[],
    ),
    (
        "agent-permissions-restart",
        "POST",
        "/api/system/agent-permissions/restart",
        &[],
    ),
    ("agent-install", "GET", "/api/system/agent-install", &[]),
    (
        "agent-install-replace",
        "POST",
        "/api/system/agent-install/replace",
        &[],
    ),
    ("ops-env", "GET", "/api/system/ops-env", &[]),
    ("ops-run-status", "GET", "/api/system/ops-run", &[]),
    ("ops-run-start", "POST", "/api/system/ops-run", &[]),
    ("ops-run-stop", "POST", "/api/system/ops-run/stop", &[]),
    ("settings-notify", "POST", "/api/settings/notify", &[]),
    ("settings-tunnel", "POST", "/api/settings/tunnel", &[]),
    (
        "tunnel-restart",
        "POST",
        "/api/tunnel/restart/:provider",
        &["provider"],
    ),
    (
        "tunnel-sakurafrp-public-url",
        "POST",
        "/api/tunnel/sakurafrp/public-url",
        &[],
    ),
    ("tunnel-funnel", "POST", "/api/tunnel/funnel", &[]),
    (
        "settings-access-token",
        "POST",
        "/api/settings/access-token",
        &[],
    ),
    ("settings-power", "POST", "/api/settings/power", &[]),
    (
        "settings-power-auto-unlock",
        "POST",
        "/api/settings/power/auto-unlock",
        &[],
    ),
    (
        "settings-power-unlock-password-set",
        "POST",
        "/api/settings/power/unlock-password",
        &[],
    ),
    (
        "settings-power-unlock-password-clear",
        "DELETE",
        "/api/settings/power/unlock-password",
        &[],
    ),
    (
        "settings-power-unlock-password-authorize",
        "POST",
        "/api/settings/power/unlock-password/authorize",
        &[],
    ),
    (
        "settings-task-attribution",
        "POST",
        "/api/settings/task-attribution",
        &[],
    ),
    ("skill-sync-status", "GET", "/api/skill-sync/status", &[]),
    ("skill-sync-run", "POST", "/api/skill-sync/run", &[]),
];

fn capture(handlers: L<'_>) -> Result<L<'_>> {
    let app = obj(handlers)?;
    for (name, verb) in [
        ("get", "GET"),
        ("put", "PUT"),
        ("post", "POST"),
        ("patch", "PATCH"),
        ("delete", "DELETE"),
    ] {
        let env = crate::host_methods::env(handlers);
        let f = crate::host_methods::variadic_method(&env, handlers, name, 1, move |h, a| {
            let path = a.first().copied().unwrap_or(undef(h)?);
            let handler = if a.len() > 1 {
                a[a.len() - 1]
            } else {
                undef(h)?
            };
            put(
                h,
                cat(h, &[text(h, verb)?, text(h, " ")?, string(path)?])?,
                handler,
            )?;
            undef(h)
        })?;
        app.set_key(text(app, name)?, L::from_raw(handlers.env(), f.raw()))?;
    }
    app.set(c"use", function(handlers, "use", 0, 0, |h, _| undef(h))?)?;
    Ok(app)
}

fn run<'a>(handler: L<'a>, req: L<'a>) -> Result<L<'a>> {
    let frame = call(req.global()?.get(c"Promise")?, c"withResolvers", &[])?;
    frame.set(
        c"reply",
        fields(
            req,
            &[
                ("status", num(req, 200.)?),
                ("body", null(req)?),
                ("headers", array(req)?),
            ],
        )?,
    )?;
    let res = methods(
        frame,
        &[
            ("status", 1, |f, a| {
                f.get(c"reply")?.set(c"status", a[0])?;
                f.get(c"res")
            }),
            ("set", 2, header),
            ("setHeader", 2, header),
            ("type", 1, |f, a| {
                let v = string(or(a[0], text(f, "")?)?)?;
                let t = if v.is_string("html")? || v.is_string("text/html")? {
                    text(f, "text/html; charset=utf-8")?
                } else if call(v, c"startsWith", &[text(f, "text/")?])?.truthy()?
                    && !call(v, c"includes", &[text(f, "charset=")?])?.truthy()?
                {
                    cat(f, &[v, text(f, "; charset=utf-8")?])?
                } else {
                    v
                };
                f.get(c"reply")?.set(c"contentType", t)?;
                f.get(c"res")
            }),
            ("json", 1, json),
            ("send", 1, |f, a| {
                if call(f.global()?.get(c"Buffer")?, c"isBuffer", &[a[0]])?.truthy()? {
                    return Err(
                        error_value(f, "host-ops host does not relay binary bodies")?.throw_error(),
                    );
                }
                json(f, a)
            }),
            ("end", 1, |f, a| {
                if a[0].undefined()? {
                    f.get(c"reply")?.set(c"bare", flag(f, true)?)?;
                } else {
                    f.get(c"reply")?.set(c"body", a[0])?;
                }
                finish(f)
            }),
        ],
    )?;
    res.set(c"headersSent", flag(req, false)?)?;
    frame.set(c"res", res)?;
    drive(frame, handler, req, res)
}
fn header<'a>(f: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    push(
        f.get(c"reply")?.get(c"headers")?,
        array_of(f, &[string(a[0])?, string(a[1])?])?,
    )?;
    f.get(c"res")
}
fn json<'a>(f: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    f.get(c"reply")?
        .set(c"body", with_default(a[0], null(f)?)?)?;
    finish(f)
}
fn object_or_empty(v: L<'_>) -> Result<L<'_>> {
    if v.truthy()? && object(v)? {
        Ok(v)
    } else {
        obj(v)
    }
}
fn report<'a>(s: L<'a>, e: L<'a>, label: &str, key: &std::ffi::CStr) -> Result<()> {
    call(
        s.global()?.get(c"console")?,
        c"error",
        &[cat(
            s,
            &[
                text(s, "[host-ops-host] ")?,
                string(s.get(c"body")?.get(c"op")?)?,
                text(s, label)?,
                string(or(e.optional(key)?, e)?)?,
            ],
        )?],
    )?;
    Ok(())
}
fn invoke(s: L<'_>) -> Result<L<'_>> {
    let b = s.get(c"body")?;
    let op = b.get(c"op")?;
    // Map lookup intentionally does not coerce doctor operation keys.
    for (name, service, method) in [
        ("env-doctor-start", c"envDoctor", c"start"),
        ("env-doctor-run", c"envDoctor", c"get"),
        ("env-doctor-cancel", c"envDoctor", c"cancel"),
        ("session-doctor-start", c"doctor", c"start"),
        ("session-doctor-list", c"doctor", c"list"),
        ("doctor-run", c"doctor", c"get"),
        ("doctor-cancel", c"doctor", c"cancel"),
    ] {
        if op.is_string(name)? {
            let work = async_result(s, || {
                call(s.get(c"deps")?.get(service)?, method, &[b.get(c"input")?])
            })?;
            let work = then(work, s, |s, a| fields(s, &[("result", a[0])]))?;
            return recover(work, s, |s, a| {
                report(s, a[0], " threw: ", c"stack")?;
                thrown(a[0])
            });
        }
    }
    let ops = root(s)?.get(c"ops")?;
    if !own(ops, op)? {
        return root(s)?.get(c"unknown");
    }
    let spec = ops.get_key(op)?;
    let method = spec.get(c"method")?;
    let path = spec.get(c"path")?;
    let handler = get(s.get(c"handlers")?, cat(s, &[method, text(s, " ")?, path])?)?;
    if !callable(handler)? {
        return root(s)?.get(c"unknown");
    }
    let params = obj(s)?;
    spec.get(c"params")?
        .for_each(|key| params.set_key(key, b.get_key(key)?))?;
    let headers = object_or_empty(b.get(c"headers")?)?;
    let local = b.get(c"local")?.is_true()?;
    let url = b.get(c"originalUrl")?;
    let id = b.get(c"requestId")?;
    let req = fields(
        s,
        &[
            ("method", method),
            ("path", path),
            (
                "originalUrl",
                if url.kind()? == sys::ValueType::napi_string {
                    url
                } else {
                    path
                },
            ),
            ("params", params),
            ("query", object_or_empty(b.get(c"query")?)?),
            ("body", with_default(b.get(c"body")?, null(s)?)?),
            ("headers", headers),
            ("protocol", text(s, "http")?),
            ("local", flag(s, local)?),
            (
                "socket",
                fields(
                    s,
                    &[(
                        "remoteAddress",
                        text(s, if local { "127.0.0.1" } else { "203.0.113.9" })?,
                    )],
                )?,
            ),
            (
                "id",
                if id.kind()? == sys::ValueType::napi_string {
                    id
                } else {
                    undef(s)?
                },
            ),
            (
                "get",
                function(headers, "get", 1, 1, |h, a| {
                    h.get_key(call(string(a[0])?, c"toLowerCase", &[])?)
                })?,
            ),
        ],
    )?;
    let work = async_result(s, || run(handler, req))?;
    let work = then(work, s, |s, a| {
        if s.get(c"body")?.get(c"op")?.is_string("update-status")? {
            copy(
                a[0],
                &[
                    ("body", stringify(a[0].get(c"body")?)?),
                    ("contentType", text(s, "application/json; charset=utf-8")?),
                ],
            )
        } else {
            Ok(a[0])
        }
    })?;
    recover(work, s, |s, a| {
        report(s, a[0], " threw: ", c"stack")?;
        thrown(a[0])
    })
}
fn mount<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    if !callable(a[0].optional(c"post")?)? {
        return Err(s.type_error("[host-ops-host] Express app is required"));
    }
    let local = or(
        default_object(a[1])?.get(c"isLocal")?,
        root(s)?.get(c"isLocal")?,
    )?;
    let handler = function(s, "hostOperation", 2, 2, |s, a| {
        let f = copy(
            s,
            &[
                ("body", host_read_routes::object_body(a[0])?),
                ("res", a[1]),
            ],
        )?;
        let work = then(undef(s)?, f, |s, _| invoke(s))?;
        call(
            work,
            c"then",
            &[
                function(f, "reply", 1, 1, |s, a| {
                    let res = s.get(c"res")?;
                    if a[0].equals(root(s)?.get(c"unknown")?)? {
                        return error(res, 400, "unknown host operation", false);
                    }
                    send(
                        res,
                        None,
                        fields(
                            s,
                            &[
                                ("ok", flag(s, true)?),
                                ("value", with_default(a[0], null(s)?)?),
                            ],
                        )?,
                    )
                })?,
                function(f, "failed", 1, 1, |s, a| {
                    report(s, a[0], " failed: ", c"message")?;
                    error(s.get(c"res")?, 500, "internal_error", false)
                })?,
            ],
        )
    })?;
    host_read_routes::register(a[0], PATH, local, handler)
}
fn skill<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let (app, runtime) = (a[0], a[1]);
    if !callable(app.optional(c"get")?)? || !callable(app.optional(c"post")?)? {
        return Err(p.type_error("skill sync routes require Express get/post"));
    }
    for key in [c"getStatus", c"runNow"] {
        if !callable(runtime.optional(key)?)? {
            return Err(p.type_error(&format!(
                "skill sync runtime missing: {}",
                key.to_string_lossy()
            )));
        }
    }
    let state = fields(p, &[("ports", p), ("runtime", runtime)])?;
    for (method, path, run) in [
        (c"get", "/api/skill-sync/status", false),
        (c"post", "/api/skill-sync/run", true),
    ] {
        let h = function(state, "skillSync", 2, 2, move |s, a| {
            call(
                root(s)?.get(c"addon")?,
                c"skillSyncResponse",
                &[
                    s.get(c"runtime")?,
                    a[1],
                    flag(s, run)?,
                    root(s)?.get(c"sanitize")?,
                ],
            )
        })?;
        call(app, method, &[text(p, path)?, h])?;
    }
    undef(p)
}
fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let d = default_object(a[0])?;
    // Capture runtime identities once, before mounting (the retired destructuring boundary).
    let services = pick(
        d,
        &[
            c"express",
            c"serverRestart",
            c"update",
            c"hostWrite",
            c"skillSync",
            c"envDoctor",
            c"doctor",
        ],
    )?;
    if !callable(services.get(c"express")?.optional(c"json")?)? {
        return Err(p.type_error("[host-ops-host] express is required"));
    }
    for key in [c"serverRestart", c"update"] {
        if !callable(services.get(key)?.optional(c"mountRoutes")?)? {
            return Err(p.type_error(&format!(
                "[host-ops-host] {} route runtime is required",
                key.to_string_lossy()
            )));
        }
    }
    for (key, message) in [
        (c"hostWrite", "host write dependencies are required"),
        (c"skillSync", "skill sync runtime is required"),
    ] {
        let v = services.get(key)?;
        if !v.truthy()? || !object(v)? {
            return Err(p.type_error(&format!("[host-ops-host] {message}")));
        }
    }
    if !services.get(c"envDoctor")?.truthy()? || !services.get(c"doctor")?.truthy()? {
        return Err(p.type_error("[host-ops-host] doctor services are required"));
    }
    let handlers = map(p)?;
    let app = capture(handlers)?;
    call(services.get(c"serverRestart")?, c"mountRoutes", &[app])?;
    call(services.get(c"update")?, c"mountRoutes", &[app])?;
    for (factory, key) in [
        (c"createDeveloperToolsRoutes", c"developerTools"),
        (c"createMacosPrivacyRoutes", c"macosPrivacy"),
        (c"createOpsTerminalRoutes", c"opsTerminal"),
    ] {
        call(
            call(p, factory, &[or(d.get(key)?, obj(p)?)?])?,
            c"mountRoutes",
            &[app],
        )?;
    }
    let write = copy(
        services.get(c"hostWrite")?,
        &[(
            "isLocalRequest",
            function(p, "isLocalRequest", 1, 1, |_, a| {
                flag(a[0], a[0].get(c"local")?.is_true()?)
            })?,
        )],
    )?;
    call(p, c"mountHostWriteRoutes", &[app, write])?;
    skill(p, &mut [app, services.get(c"skillSync")?])?;
    let state = fields(
        p,
        &[("ports", p), ("deps", services), ("handlers", handlers)],
    )?;
    fields(
        p,
        &[
            ("app", app),
            ("handlers", handlers),
            ("mountRoute", function(state, "mountRoute", 1, 2, mount)?),
        ],
    )
}
#[napi]
pub fn host_ops_host_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let ops = obj(p)?;
    for &(op, method, path, params) in OPS {
        ops.set_key(
            text(p, op)?,
            fields(
                p,
                &[
                    ("method", text(p, method)?),
                    ("path", text(p, path)?),
                    ("params", strings(p, params)?),
                ],
            )?,
        )?;
    }
    p.set(c"ops", ops)?;
    p.set(
        c"unknown",
        p.global()?
            .get(c"Symbol")?
            .call_plain(&[text(p, "unknown")?])?,
    )?;
    let api = defaulted_methods(
        p,
        &[
            ("createHostOpsHost", 0, 1, create),
            ("mountSkillSyncRoutes", 2, 2, skill),
            ("createCaptureApp", 1, 1, |_, a| capture(a[0])),
            ("runHandler", 2, 2, |_, a| run(a[0], a[1])),
            ("thrownEnvelope", 1, 1, |_, a| thrown(a[0])),
        ],
    )?;
    api.set(c"HOST_PATH", text(p, PATH)?)?;
    api.set(c"OPS", ops)?;
    Ok(api.raw())
}

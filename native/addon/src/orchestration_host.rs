//! Internal orchestration relay. Rust owns registration, request reconstruction
//! and response ordering; the existing batch-26 handlers remain the sole owner
//! of orchestration operations. Express and the live supervisor are host ports.
use crate::event_push_ports::util::*;
use napi_derive::napi;

mod operations;

fn addon(p: L<'_>) -> Result<L<'_>> {
    p.get(c"addon")
}
fn object_or<'a>(v: L<'a>, fallback: L<'a>) -> Result<L<'a>> {
    Ok(if v.truthy()? && object(v)? {
        v
    } else {
        fallback
    })
}
fn optional_string(v: L<'_>) -> Result<L<'_>> {
    Ok(if v.kind()? == sys::ValueType::napi_string {
        v
    } else {
        undef(v)?
    })
}

fn capture_app(handlers: L<'_>) -> Result<L<'_>> {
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
        app.set_key(text(handlers, name)?, raw_value(handlers, f.raw()))?;
    }
    app.set(c"use", function(handlers, "use", 0, 0, |p, _| undef(p))?)?;
    Ok(app)
}
fn raw_value(p: L<'_>, value: sys::napi_value) -> L<'_> {
    L::from_raw(p.env(), value)
}

fn response<'a>(handler: L<'a>, req: L<'a>) -> Result<L<'a>> {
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
                let value = string(or(a[0], text(f, "")?)?)?;
                let value = if value.is_string("html")? || value.is_string("text/html")? {
                    text(f, "text/html; charset=utf-8")?
                } else if call(value, c"startsWith", &[text(f, "text/")?])?.truthy()?
                    && !call(value, c"includes", &[text(f, "charset=")?])?.truthy()?
                {
                    cat(f, &[value, text(f, "; charset=utf-8")?])?
                } else {
                    value
                };
                f.get(c"reply")?.set(c"contentType", value)?;
                f.get(c"res")
            }),
            ("json", 1, |f, a| {
                f.get(c"reply")?
                    .set(c"body", with_default(a[0], null(f)?)?)?;
                crate::captured_response::finish(f)
            }),
            ("send", 1, |f, a| {
                if call(f.global()?.get(c"Buffer")?, c"isBuffer", &[a[0]])?.truthy()? {
                    return Err(
                        error_value(f, "host-ops host does not relay binary bodies")?.throw_error(),
                    );
                }
                f.get(c"reply")?
                    .set(c"body", with_default(a[0], null(f)?)?)?;
                crate::captured_response::finish(f)
            }),
            ("end", 1, |f, a| {
                if a[0].undefined()? {
                    f.get(c"reply")?.set(c"bare", flag(f, true)?)?;
                } else {
                    f.get(c"reply")?.set(c"body", a[0])?;
                }
                crate::captured_response::finish(f)
            }),
        ],
    )?;
    res.set(c"headersSent", flag(req, false)?)?;
    frame.set(c"res", res)?;
    crate::captured_response::drive(frame, handler, req, res)
}
fn header<'a>(f: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    push(
        f.get(c"reply")?.get(c"headers")?,
        array_of(f, &[string(a[0])?, string(a[1])?])?,
    )?;
    f.get(c"res")
}
fn invoke_route<'a>(s: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(s, || {
        let p = s.get(c"ports")?;
        let body = s.get(c"body")?;
        let key = body.get(c"op")?;
        let key = if key.kind()? == sys::ValueType::napi_symbol {
            key
        } else {
            string(key)?
        };
        let spec = p.get(c"OPS")?.get_key(key)?;
        if !spec.truthy()? {
            return p.get(c"unknown");
        }
        let method = spec.get(c"method")?;
        let path = spec.get(c"path")?;
        let handler = get(s.get(c"handlers")?, cat(s, &[method, text(s, " ")?, path])?)?;
        if !callable(handler)? {
            return p.get(c"unknown");
        }
        let params = obj(s)?;
        spec.get(c"params")?
            .for_each(|name| params.set_key(name, body.get_key(name)?))?;
        if !body.get(c"operationId")?.nullish()? && params.get(c"opId")?.nullish()? {
            params.set(c"opId", body.get(c"operationId")?)?;
        }
        let headers = object_or(body.get(c"headers")?, obj(s)?)?;
        let local = body.get(c"local")?.is_true()?;
        let url = body.get(c"originalUrl")?;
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
                ("query", object_or(body.get(c"query")?, obj(s)?)?),
                ("body", with_default(body.get(c"body")?, null(s)?)?),
                ("grant", object_or(body.get(c"grant")?, null(s)?)?),
                ("settle", body.get(c"settle")?),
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
                ("id", optional_string(body.get(c"requestId")?)?),
                (
                    "correlationId",
                    optional_string(body.get(c"correlationId")?)?,
                ),
                (
                    "get",
                    function(headers, "get", 1, 1, |h, a| {
                        h.get_key(call(string(a[0])?, c"toLowerCase", &[])?)
                    })?,
                ),
            ],
        )?;
        let pending = async_result(s, || response(handler, req))?;
        recover(pending, s, |s, a| {
            let detail = or(a[0].optional(c"stack")?, a[0])?;
            call(
                s.global()?.get(c"console")?,
                c"error",
                &[cat(
                    s,
                    &[
                        text(s, "[orchestration-host] ")?,
                        string(s.get(c"body")?.get(c"op")?)?,
                        text(s, " threw: ")?,
                        string(detail)?,
                    ],
                )?],
            )?;
            crate::captured_response::thrown(a[0])
        })
    })
}
fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let deps = default_object(a[0])?;
    if !callable(deps.get(c"express")?.optional(c"json")?)? {
        return Err(p.type_error("[orchestration-host] express is required"));
    }
    let handlers = map(p)?;
    let state = fields(p, &[("ports", p), ("handlers", handlers)])?;
    fields(
        p,
        &[
            ("app", capture_app(handlers)?),
            ("handlers", handlers),
            (
                "mountRoute",
                function(state, "mountRoute", 1, 2, |s, a| {
                    if !callable(a[0].optional(c"post")?)? {
                        return Err(s.type_error("[orchestration-host] Express app is required"));
                    }
                    let scope = copy(
                        s,
                        &[(
                            "isLocal",
                            or(
                                default_object(a[1])?.get(c"isLocal")?,
                                s.get(c"ports")?.get(c"isLocal")?,
                            )?,
                        )],
                    )?;
                    call(
                        a[0],
                        c"post",
                        &[
                            s.get(c"ports")?.get(c"HOST_PATH")?,
                            function(scope, "orchestrationHost", 2, 2, |s, a| {
                                if !s.get(c"isLocal")?.call_plain(&[a[0]])?.truthy()? {
                                    return error(a[1], 404, "not found", false);
                                }
                                let body = crate::host_read_routes::object_body(a[0])?;
                                let frame = copy(s, &[("body", body), ("res", a[1])])?;
                                let pending = then(undef(s)?, frame, invoke_route)?;
                                call(
                                    pending,
                                    c"then",
                                    &[
                                        function(frame, "reply", 1, 1, |s, a| {
                                            if a[0].equals(s.get(c"ports")?.get(c"unknown")?)? {
                                                return error(
                                                    s.get(c"res")?,
                                                    400,
                                                    "unknown host operation",
                                                    false,
                                                );
                                            }
                                            send(
                                                s.get(c"res")?,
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
                                        function(frame, "failed", 1, 1, |s, a| {
                                            call(
                                                s.global()?.get(c"console")?,
                                                c"error",
                                                &[cat(
                                                    s,
                                                    &[
                                                        text(s, "[orchestration-host] ")?,
                                                        string(s.get(c"body")?.get(c"op")?)?,
                                                        text(s, " failed: ")?,
                                                        string(or(
                                                            a[0].optional(c"message")?,
                                                            a[0],
                                                        )?)?,
                                                    ],
                                                )?],
                                            )?;
                                            error(s.get(c"res")?, 500, "internal_error", false)
                                        })?,
                                    ],
                                )
                            })?,
                        ],
                    )?;
                    undef(s)
                })?,
            ),
        ],
    )
}

fn aux<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let d = default_object(a[0])?;
    let records = d.get(c"records")?;
    if !callable(records.optional(c"get")?)? {
        return Err(p.type_error("aux run records map required"));
    }
    let get_log = d.get(c"getLog")?;
    let get_log = if get_log.undefined()? {
        let log = d.get(c"log")?;
        if log.nullish()? {
            return Err(p.type_error("aux run log getter required"));
        }
        function(log, "getLog", 0, 0, |log, _| Ok(log))?
    } else {
        get_log
    };
    if !callable(get_log)? {
        return Err(p.type_error("aux run log getter required"));
    }
    let state = fields(
        p,
        &[
            ("addon", addon(p)?),
            ("records", records),
            ("getLog", get_log),
        ],
    )?;
    methods(
        state,
        &[("mountRoutes", 1, |s, a| {
            if !callable(a[0].optional(c"get")?)? {
                return Err(s.type_error("Express app.get required"));
            }
            for (detail, path) in [
                (false, "/api/sessions/:id/aux-runs"),
                (true, "/api/sessions/:id/aux-runs/:runId"),
            ] {
                call(
                    a[0],
                    c"get",
                    &[
                        text(s, path)?,
                        function(s, "auxRun", 2, 2, move |s, a| {
                            call(
                                addon(s)?,
                                c"auxRunResponse",
                                &[
                                    s.get(c"records")?,
                                    s.get(c"getLog")?,
                                    flag(s, detail)?,
                                    a[0],
                                    a[1],
                                ],
                            )
                        })?,
                    ],
                )?;
            }
            undef(s)
        })],
    )?
    .freeze()
}
fn unattended<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let app = a[0];
    if !callable(app.optional(c"get")?)? || !callable(app.optional(c"post")?)? {
        return Err(p.type_error("[unattended-routes] Express app is required"));
    }
    let deps = default_object(a[1])?;
    let records = deps.get(c"records")?;
    if !callable(records.optional(c"get")?)? {
        return Err(p.type_error("[unattended-routes] records map is required"));
    }
    let limits = p.get(c"getLimits")?.call_plain(&[])?;
    let state = fields(
        p,
        &[
            ("addon", addon(p)?),
            ("records", records),
            ("deps", deps),
            ("limits", limits),
        ],
    )?;
    state.set(
        c"settle",
        function(state, "settle", 2, 2, |s, a| {
            let frame = copy(s, &[("res", a[0])])?;
            then(a[1], frame, |s, a| {
                call(
                    addon(s)?,
                    c"unattendedRouteResult",
                    &[s.get(c"res")?, a[0], s.get(c"limits")?],
                )
            })
        })?,
    )?;
    for (method, write) in [(c"get", false), (c"post", true)] {
        call(
            app,
            method,
            &[
                text(p, "/api/sessions/:id/unattended")?,
                function(state, "unattended", 2, 2, move |s, a| {
                    let run = || {
                        call(
                            addon(s)?,
                            c"unattendedRouteRequest",
                            &[s, flag(s, write)?, a[0], a[1]],
                        )
                    };
                    if write {
                        async_result(s, run)
                    } else {
                        run()
                    }
                })?,
            ],
        )?;
    }
    undef(p)
}

#[napi]
pub fn orchestration_host_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let ops = obj(p)?;
    for &(name, method, path, params) in operations::OPS {
        ops.set_key(
            text(p, name)?,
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
    p.set(c"OPS", ops)?;
    p.set(c"HOST_PATH", text(p, "/api/__host/orchestration")?)?;
    p.set(
        c"unknown",
        p.global()?
            .get(c"Symbol")?
            .call_plain(&[text(p, "unknown")?])?,
    )?;
    let api = fields(p, &[("HOST_PATH", p.get(c"HOST_PATH")?), ("OPS", ops)])?;
    api.spread_from(defaulted_methods(
        p,
        &[
            ("createOrchestrationRoutes", 1, 1, |p, a| {
                let delay = function(p, "delay", 1, 1, |p, a| promise_after(p, a[0]))?;
                call(
                    addon(p)?,
                    c"createOrchestrationRouteHandlers",
                    &[a[0], p.get(c"OPS")?, delay],
                )
            }),
            ("mountUnattendedRoutes", 1, 2, unattended),
            ("createOrchestrationHost", 0, 1, create),
            ("createAuxRunRoutes", 0, 1, aux),
        ],
    )?)?;
    Ok(api.raw())
}

//! Native task-route host composition. Express and caller-owned live handlers
//! remain ports until their runtime owners migrate; dispatch and envelopes live here.
use crate::host_api::*;
use napi_derive::napi;
const HOST_PATH: &str = "/api/__host/task-routes";
fn wrap<'a>(s: L<'a>, key: &str, v: L<'a>) -> Result<L<'a>> {
    fields(s, &[(key, v)])
}
fn ok(r: L<'_>) -> Result<bool> {
    let b = r.get(c"body")?;
    Ok(r.get(c"status")?.equals(num(r, 200.)?)?
        && b.truthy()?
        && object(b)?
        && b.get(c"ok")?.equals(flag(r, true)?)?)
}
fn capture(s: L<'_>) -> Result<L<'_>> {
    let reply = fields(s, &[("status", num(s, 200.)?), ("body", null(s)?)])?;
    let state = fields(s, &[("reply", reply)])?;
    let res = methods(
        state,
        &[
            ("status", 1, |s, a| {
                s.get(c"reply")?.set(c"status", a[0])?;
                s.get(c"res")
            }),
            ("json", 1, |s, a| {
                s.get(c"reply")?
                    .set(c"body", with_default(a[0], null(s)?)?)?;
                s.get(c"res")
            }),
            ("send", 1, |s, a| {
                s.get(c"reply")?
                    .set(c"body", with_default(a[0], null(s)?)?)?;
                s.get(c"res")
            }),
            ("set", 0, |s, _| s.get(c"res")),
            ("setHeader", 0, |s, _| s.get(c"res")),
            ("end", 1, |s, a| {
                if !a[0].undefined()? {
                    s.get(c"reply")?.set(c"body", a[0])?;
                }
                s.get(c"res")
            }),
        ],
    )?;
    res.set(c"headersSent", flag(s, false)?)?;
    state.set(c"res", res)?;
    Ok(state)
}
fn port<'a>(s: L<'a>, name: &std::ffi::CStr, ctx: L<'a>) -> Result<L<'a>> {
    let f = s.get(c"deps")?.get(c"ports")?.get(name)?;
    if !callable(f)? {
        return Err(s.type_error(&format!(
            "[task-routes-host] dependency missing: ports.{}",
            name.to_string_lossy()
        )));
    }
    let cap = capture(s)?;
    then(
        f.call_plain(&[ctx, cap.get(c"res")?])?,
        cap.get(c"reply")?,
        constant,
    )
}
fn project<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let r = a[0];
    let b = r.get(c"body")?;
    let op = s.get(c"selectedOp")?;
    if fold_string(op)?.starts_with("planning-") {
        if ok(r)? {
            return pick(b, &[c"task", c"revision"]);
        }
        if b.truthy()?
            && object(b)?
            && b.get(c"error")?.kind()? == sys::ValueType::napi_string
            && r.get(c"status")?.equals(call(
                s.get(c"api")?,
                c"responseStatus",
                &[b.get(c"error")?],
            )?)?
        {
            return wrap(s, "outcome", b);
        }
    } else if op.is_string("retention-preview")? && ok(r)? {
        let out = pick(b, &[c"limit", c"count", c"maxBatch"])?;
        let tasks = b.get(c"tasks")?;
        let tasks = if tasks.is_array()? { tasks } else { array(s)? };
        let entries = call(
            tasks,
            c"map",
            &[function(s, "entry", 1, 1, |s, a| {
                let t = a[0];
                fields(
                    s,
                    &[
                        ("id", t.get(c"id")?),
                        ("title", t.get(c"title")?),
                        ("at", t.get(c"lastInteractionAt")?),
                    ],
                )
            })?],
        )?;
        let ids = call(
            tasks,
            c"map",
            &[function(s, "id", 1, 1, |_, a| a[0].get(c"id"))?],
        )?;
        out.set(c"entries", entries)?;
        out.set(c"idOrder", ids)?;
        return Ok(out);
    } else if op.is_string("retention-delete")? && ok(r)? {
        return pick(b, &[c"deleted", c"skipped", c"count", c"limit"]);
    }
    wrap(s, "reply", r)
}
fn invoke(s: L<'_>) -> Result<L<'_>> {
    let d = s.get(c"deps")?;
    let b = s.get(c"body")?;
    let op = b.get(c"op")?;
    // Strict string dispatch: objects and symbols never coerce into operations.
    if op.kind()? != sys::ValueType::napi_string {
        return s.get(c"unknown");
    }
    let name = fold_string(op)?;
    let p = match name.as_str() {
        "planning-create" => Some(c"planningCreate"),
        "planning-update" | "planning-alias" => Some(c"planningUpdate"),
        "planning-rename" => Some(c"planningRename"),
        "planning-move" => Some(c"planningMove"),
        "retention-preview" => Some(c"retentionPreview"),
        "retention-delete" => Some(c"retentionDelete"),
        "task-status" => Some(c"status"),
        "task-delete" => Some(c"delete"),
        "task-relocate" => Some(c"relocate"),
        "task-chat-session" => Some(c"chatSession"),
        _ => None,
    };
    if let Some(p) = p {
        let ctx = match name.as_str() {
            "planning-create" => pick(b, &[c"body"]),
            "retention-preview" => pick(b, &[c"dirId"]),
            "retention-delete" => fields(
                s,
                &[
                    ("dirId", b.get(c"dirId")?),
                    ("body", pick(b, &[c"taskIds"])?),
                ],
            ),
            "task-chat-session" => pick(b, &[c"taskId"]),
            _ => pick(b, &[c"taskId", c"body"]),
        }?;
        s.set(c"selectedOp", op)?;
        return then(port(s, p, ctx)?, s, project);
    }
    match name.as_str() {
        "search-board" => {
            let q = pick(b, &[c"query", c"limit"])?;
            for k in [c"dirId", c"dirIds", c"statuses"] {
                q.set(k, with_default(b.get(k)?, null(s)?)?)?;
            }
            let score = b.get(c"minScore")?;
            q.set(
                c"minScore",
                if score.nullish()? {
                    num(s, f64::INFINITY)?
                } else {
                    score
                },
            )?;
            then(call(d.get(c"search")?, c"searchBoard", &[q])?, s, |s, a| {
                let r = a[0];
                if !r.get(c"status")?.equals(num(s, 200.)?)? {
                    wrap(s, "reply", r)
                } else {
                    wrap(s, "results", r.get(c"body")?.get(c"results")?)
                }
            })
        }
        "search-messages-scope" => call(d.get(c"search")?, c"messageScope", &[]),
        "search-messages" => {
            let result = async_result(s, || {
                let q = fields(
                    s,
                    &[("text", b.get(c"query")?), ("limit", b.get(c"limit")?)],
                )?;
                for k in [c"kinds", c"refIds", c"dirId", c"taskId"] {
                    q.set(k, with_default(b.get(k)?, null(s)?)?)?;
                }
                call(d.get(c"search")?, c"findMessages", &[q])
            })?;
            let result = then(result, s, |s, a| wrap(s, "results", a[0]))?;
            recover(result, s, |s, _| {
                wrap(
                    s,
                    "reply",
                    fields(
                        s,
                        &[
                            ("status", num(s, 503.)?),
                            (
                                "body",
                                fields(s, &[("error", text(s, "message_search_unavailable")?)])?,
                            ),
                        ],
                    )?,
                )
            })
        }
        "mark-achieved-facts" => call(d.get(c"taskGoal")?, c"facts", &[b.get(c"taskId")?]),
        "mark-achieved-write" => match call(
            d.get(c"taskGoal")?,
            c"write",
            &[b.get(c"taskId")?, b.get(c"sessionId")?],
        ) {
            Ok(v) => Ok(v),
            Err(e) => {
                let e = match s.exception_value()? {
                    Some(e) => e,
                    None => error_value(s, &e.reason)?,
                };
                let status = e.get(c"status")?;
                let body = fields(
                    s,
                    &[
                        ("ok", flag(s, false)?),
                        (
                            "code",
                            fallback(e.get(c"code")?, V::from("mark_achieved_failed"))?,
                        ),
                        (
                            "message",
                            if status.truthy()? {
                                e.get(c"message")?
                            } else {
                                text(s, "Request failed")?
                            },
                        ),
                    ],
                )?;
                wrap(
                    s,
                    "reply",
                    fields(
                        s,
                        &[
                            ("status", fallback(status, V::Number(500.))?),
                            ("body", body),
                        ],
                    )?,
                )
            }
        },
        "task-graph" => call(d.get(c"taskGraph")?, c"buildHostGraph", &[b.get(c"dirId")?]),
        "attribution-mode" => wrap(s, "mode", call(d, c"attributionMode", &[])?),
        _ => s.get(c"unknown"),
    }
}
fn mount<'a>(api: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let app = a[0];
    let d = default_object(a[1])?;
    if !app.truthy()? || !callable(app.get(c"post")?)? {
        return Err(api.type_error("[task-routes-host] Express-compatible app is required"));
    }
    if !d.truthy()? || !object(d)? {
        return Err(api.type_error("[task-routes-host] dependencies are required"));
    }
    for (key, method) in [
        (c"ports", None),
        (c"search", Some(c"searchBoard")),
        (c"taskGoal", Some(c"facts")),
        (c"taskGraph", Some(c"buildHostGraph")),
        (c"attributionMode", None),
    ] {
        let v = d.get(key)?;
        let valid = if let Some(m) = method {
            v.truthy()? && callable(v.get(m)?)?
        } else if key == c"ports" {
            v.truthy()? && object(v)?
        } else {
            callable(v)?
        };
        if !valid {
            return Err(api.type_error(&format!(
                "[task-routes-host] dependency missing: {}",
                key.to_string_lossy()
            )));
        }
    }
    let local = d.get(c"isLocal")?;
    let local = if local.truthy()? {
        local
    } else {
        api.get(c"isLocal")?
    };
    let state = fields(
        api,
        &[
            ("api", api),
            ("deps", d),
            ("local", local),
            ("unknown", fields(api, &[])?),
        ],
    )?;
    let handler = function(state, "taskRoutesHost", 2, 2, |s, a| {
        if !s.get(c"local")?.call_plain(&[a[0]])?.truthy()? {
            return error(a[1], 404, "not found", false);
        }
        let b = a[0].get(c"body")?;
        let b = if b.truthy()? && object(b)? && !b.is_array()? {
            b
        } else {
            fields(s, &[])?
        };
        let req = fields(
            s,
            &[
                ("api", s.get(c"api")?),
                ("deps", s.get(c"deps")?),
                ("unknown", s.get(c"unknown")?),
                ("body", b),
                ("res", a[1]),
            ],
        )?;
        let promise = then(undef(s)?, req, |s, _| invoke(s))?;
        call(
            promise,
            c"then",
            &[
                function(req, "reply", 1, 1, |s, a| {
                    let res = s.get(c"res")?;
                    if a[0].equals(s.get(c"unknown")?)? {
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
                function(req, "failure", 1, 1, |s, a| {
                    let e = a[0];
                    let msg = e.optional(c"message")?;
                    let msg = if msg.truthy()? { msg } else { e };
                    let log = format!(
                        "[task-routes-host] {} failed: {}",
                        fold_string(s.get(c"body")?.get(c"op")?)?,
                        fold_string(msg)?
                    );
                    call(s.global()?.get(c"console")?, c"error", &[text(s, &log)?])?;
                    error(s.get(c"res")?, 500, "internal_error", false)
                })?,
            ],
        )
    })?;
    call(app, c"post", &[text(api, HOST_PATH)?, handler])?;
    undef(api)
}
#[napi]
pub fn task_routes_host_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let out = defaulted_methods(p, &[("mountTaskRoutesHostRoute", 1, 2, mount)])?;
    out.set(c"HOST_PATH", text(p, HOST_PATH)?)?;
    Ok(out.raw())
}

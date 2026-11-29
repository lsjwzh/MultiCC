//! Captured handlers for the gateway's orchestration routes. Dependencies are
//! live host objects, so runtime replacement and rejected promises stay observable.
mod detached;
mod dispatch;
mod peer;
mod queue;
mod waits;
use crate::event_push_ports::util::*;
use napi_derive::napi;
use std::ffi::CStr;

const OPERATIONS: &[&str] = &[
    "scheduled-message-post",
    "scheduled-messages-get",
    "scheduled-message-delete",
    "v1-session-waits",
    "session-tasks",
    "session-dispatches",
    "user-input-dismiss",
    "session-queue",
    "session-queue-action",
    "session-wait-post",
    "wait-resolve",
    "session-waits",
    "wait-cancel",
    "run-detached",
    "session-detached",
    "detached-task",
    "cross-machine-targets",
    "cross-machine-admit",
    "cross-machine-status",
    "cross-machine-cancel",
    "cross-machine-ack",
    "cross-machine-pending-receipts",
];
fn deps(p: L<'_>) -> Result<L<'_>> {
    p.get(c"deps")
}
fn runtime(p: L<'_>) -> Result<L<'_>> {
    deps(p)?.get(c"runtime")
}
fn scheduler(p: L<'_>) -> Result<L<'_>> {
    runtime(p)?.get(c"sessionScheduler")
}
fn ops(p: L<'_>) -> Result<L<'_>> {
    runtime(p)?.get(c"operations")
}
fn param<'a>(p: L<'a>, k: &CStr) -> Result<L<'a>> {
    p.get(c"req")?.get(c"params")?.get(k)
}
fn body(p: L<'_>) -> Result<L<'_>> {
    p.get(c"body")
}
fn id(p: L<'_>) -> Result<L<'_>> {
    p.get(c"id")
}
fn header<'a>(p: L<'a>, name: &str) -> Result<L<'a>> {
    call(p.get(c"req")?, c"get", &[text(p, name)?])
}
fn respond<'a>(p: L<'a>, code: i32, data: L<'a>) -> Result<L<'a>> {
    send(p.get(c"res")?, Some(code), data)
}
fn problem<'a>(p: L<'a>, code: i32, msg: &str) -> Result<L<'a>> {
    error(p.get(c"res")?, code, msg, false)
}
fn coded<'a>(p: L<'a>, status: i32, code: &str, msg: &str) -> Result<L<'a>> {
    respond(
        p,
        status,
        fields(
            p,
            &[
                ("ok", flag(p, false)?),
                ("code", text(p, code)?),
                ("error", text(p, msg)?),
            ],
        )?,
    )
}
fn result_status(v: L<'_>, missing: &str) -> Result<i32> {
    Ok(if v.get(c"ok")?.truthy()? {
        200
    } else if v.get(c"code")?.is_string(missing)? {
        404
    } else {
        409
    })
}
fn references<'a>(p: L<'a>, q: L<'a>) -> Result<L<'a>> {
    let ops = ops(p)?;
    call(
        ops,
        if callable(ops.get(c"listReferences")?)? {
            c"listReferences"
        } else {
            c"list"
        },
        &[q],
    )
}
fn v1_error<'a>(p: L<'a>, code: i32, msg: &str, name: &str, cause: Option<L<'a>>) -> Result<L<'a>> {
    let mut args = vec![
        p.get(c"req")?,
        p.get(c"res")?,
        num(p, code as f64)?,
        text(p, msg)?,
        text(p, name)?,
    ];
    if let Some(c) = cause {
        args.push(fields(p, &[("cause", c)])?)
    }
    call(deps(p)?, c"v1Error", &args)
}
fn handle_error<'a>(p: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    let e = args[0];
    let name = fold_string(p.get(c"op")?)?;
    let msg = e.optional(c"message")?;
    let status = |default: i32| -> Result<i32> {
        Ok(or(e.optional(c"statusCode")?, num(e, default as f64)?)?.number()? as i32)
    };
    let detail = |code: &str| {
        fields(
            p,
            &[
                ("ok", flag(p, false)?),
                ("code", or(e.optional(c"code")?, text(p, code)?)?),
                ("error", msg),
            ],
        )
    };
    let simple = fields(p, &[("error", msg)])?;
    match name.as_str() {
        "v1-session-waits" => v1_error(p, 500, "failed to list waits", "wait_list_failed", Some(e)),
        "scheduled-message-post" => respond(p, status(400)?, detail("invalid_scheduled_message")?),
        "scheduled-messages-get" | "scheduled-message-delete" => {
            let (status, code) = if name == "scheduled-messages-get" {
                (500, "scheduled_message_list_failed")
            } else {
                (400, "scheduled_message_cancel_failed")
            };
            respond(
                p,
                status,
                fields(
                    p,
                    &[
                        ("ok", flag(p, false)?),
                        ("code", text(p, code)?),
                        ("error", msg),
                    ],
                )?,
            )
        }
        "session-tasks" => respond(p, status(500)?, simple),
        "session-dispatches" | "user-input-dismiss" | "session-queue" | "session-waits" => {
            respond(p, 500, simple)
        }
        "session-queue-action" | "session-wait-post" | "wait-cancel" => respond(p, 400, simple),
        "wait-resolve" => respond(
            p,
            status(400)?,
            fields(p, &[("ok", flag(p, false)?), ("error", msg)])?,
        ),
        "run-detached" => {
            simple.set(c"operationId", or(e.optional(c"operationId")?, null(p)?)?)?;
            respond(p, status(400)?, simple)
        }
        "cross-machine-admit" => {
            let code = e.optional(c"statusCode")?;
            let status = if integer(code)? {
                code.number()? as i32
            } else if e.optional(c"code")?.is_string("OPERATION_CONFLICT")? {
                409
            } else {
                500
            };
            let err = detail("cross_machine_admit_failed")?;
            if !msg.truthy()? {
                err.set(c"error", string(e)?)?;
            }
            respond(p, status, err)
        }
        _ => Err(e.throw_error()),
    }
}
fn route<'a>(owner: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let req = a[0];
    let op = owner.get(c"op")?;
    let name = fold_string(op)?;
    let p = fields(
        req,
        &[
            ("req", req),
            ("res", a[1]),
            ("op", op),
            ("deps", deps(owner)?),
            ("subscriptions", owner.get(c"subscriptions")?),
            ("delay", owner.get(c"delay")?),
        ],
    )?;
    if name == "cross-machine-targets" {
        return peer::route(p, &name);
    }
    async_result(p, || handle_request(p, req, &name))
}
fn handle_request<'a>(p: L<'a>, req: L<'a>, name: &str) -> Result<L<'a>> {
    let raw = req.get(c"body")?;
    p.set(c"body", or(raw, obj(p)?)?)?;
    let needs_session = matches!(
        name,
        "scheduled-message-post"
            | "scheduled-messages-get"
            | "scheduled-message-delete"
            | "v1-session-waits"
            | "session-tasks"
            | "session-dispatches"
            | "user-input-dismiss"
            | "session-queue"
            | "session-queue-action"
            | "session-wait-post"
            | "run-detached"
            | "session-detached"
    );
    if needs_session {
        let id = param(p, c"id")?;
        let session = get(deps(p)?.get(c"records")?, id)?;
        if !session.truthy()? {
            return if name == "v1-session-waits" {
                v1_error(p, 404, "session not found", "session_not_found", None)
            } else if name.starts_with("scheduled-message") {
                respond(
                    p,
                    404,
                    fields(
                        p,
                        &[
                            ("error", text(p, "session not found")?),
                            ("code", text(p, "session_not_found")?),
                        ],
                    )?,
                )
            } else {
                problem(
                    p,
                    404,
                    if name == "user-input-dismiss" {
                        "session_not_found"
                    } else {
                        "session not found"
                    },
                )
            };
        }
        p.set(c"session", session)?;
        p.set(c"id", session.get(c"id")?)?;
    }
    if name == "run-detached" {
        let b = body(p)?;
        let command = call(
            or(b.get(c"command")?, or(b.get(c"cmd")?, text(p, "")?)?)?,
            c"toString",
            &[],
        )?;
        if !call(command, c"trim", &[])?.truthy()? {
            return problem(p, 400, "command required");
        }
        p.set(c"command", command)?;
    }
    let result = async_result(p, || match name {
        "scheduled-message-post"
        | "scheduled-messages-get"
        | "scheduled-message-delete"
        | "session-tasks"
        | "user-input-dismiss"
        | "session-queue" => simple(p, name),
        "session-dispatches" => dispatch::list(p),
        "session-queue-action" => queue::action(p),
        "v1-session-waits" | "session-waits" | "wait-cancel" | "wait-resolve"
        | "session-wait-post" => waits::route(p, name),
        "run-detached" | "session-detached" | "detached-task" => detached::route(p, name),
        _ => peer::route(p, name),
    })?;
    recover(result, p, handle_error)
}
fn simple<'a>(p: L<'a>, name: &str) -> Result<L<'a>> {
    let b = body(p)?;
    let r = runtime(p)?;
    let id = id(p)?;
    match name {
        "scheduled-message-post" => {
            let spec = fields(
                p,
                &[
                    ("sessionId", id),
                    ("message", coalesce(b.get(c"message")?, b.get(c"text")?)?),
                    (
                        "delaySeconds",
                        coalesce(b.get(c"delaySeconds")?, b.get(c"delaySec")?)?,
                    ),
                    (
                        "clientScheduleId",
                        or(header(p, "Idempotency-Key")?, b.get(c"clientScheduleId")?)?,
                    ),
                ],
            )?;
            then(call(r, c"scheduleMessage", &[spec])?, p, |p, a| {
                let dup = a[0].get(c"duplicate")?.truthy()?;
                respond(
                    p,
                    if dup { 200 } else { 201 },
                    fields(
                        p,
                        &[
                            ("ok", flag(p, true)?),
                            ("duplicate", flag(p, dup)?),
                            ("scheduledMessage", a[0]),
                        ],
                    )?,
                )
            })
        }
        "scheduled-messages-get" => then(call(r, c"listScheduledMessages", &[id])?, p, |p, a| {
            respond(
                p,
                200,
                fields(
                    p,
                    &[
                        ("ok", flag(p, true)?),
                        ("scheduledMessages", a[0]),
                        ("count", a[0].get(c"length")?),
                    ],
                )?,
            )
        }),
        "scheduled-message-delete" => then(
            call(r, c"cancelScheduledMessage", &[id, param(p, c"messageId")?])?,
            p,
            |p, a| {
                let v = spread(a[0])?;
                if !v.get(c"ok")?.truthy()? {
                    v.set(
                        c"error",
                        or(
                            v.get(c"code")?,
                            text(p, "scheduled message cannot be cancelled")?,
                        )?,
                    )?;
                }
                respond(p, result_status(v, "not_found")?, v)
            },
        ),
        "session-tasks" => {
            let ids = p.get(c"req")?.get(c"query")?.get(c"taskIds")?;
            let q = fields(p, &[("sessionId", id)])?;
            let method = if ids.undefined()? {
                c"listTasks"
            } else {
                q.set(c"taskIds", ids)?;
                c"taskActivity"
            };
            then(call(ops(p)?, method, &[q])?, p, |p, a| {
                respond(
                    p,
                    200,
                    fields(p, &[("tasks", a[0]), ("count", a[0].get(c"length")?)])?,
                )
            })
        }
        "user-input-dismiss" => {
            let rid = b.get(c"requestId")?;
            if rid.kind()? != sys::ValueType::napi_string
                || !call(rid, c"trim", &[])?.truthy()?
                || length(rid)? > 160
            {
                return problem(p, 400, "request_id_required");
            }
            then(
                call(
                    deps(p)?,
                    c"dismissUserInput",
                    &[param(p, c"id")?, call(rid, c"trim", &[])?],
                )?,
                p,
                |p, a| respond(p, if a[0].get(c"ok")?.truthy()? { 200 } else { 409 }, a[0]),
            )
        }
        _ => then(call(scheduler(p)?, c"status", &[id])?, p, |p, a| {
            respond(
                p,
                200,
                fields(p, &[("ok", flag(p, true)?), ("queue", a[0])])?,
            )
        }),
    }
}
#[napi]
pub fn create_orchestration_route_handlers(
    env: Env,
    deps_in: Unknown<'_>,
    specs: Unknown<'_>,
    delay: Unknown<'_>,
) -> Result<sys::napi_value> {
    let d = L::new(&env, deps_in);
    let check = |v: L<'_>, keys: &[&CStr], msg: &str| -> Result<()> {
        for k in keys {
            if !callable(v.optional(k)?)? {
                return Err(d.type_error(&format!("[orchestration-routes] {msg} is required")));
            }
        }
        Ok(())
    };
    if !object(d)? || d.nullish()? {
        return Err(d.type_error("[orchestration-routes] dependencies are required"));
    }
    check(d.get(c"records")?, &[c"get"], "records.get")?;
    let r = d.get(c"runtime")?;
    check(
        r,
        &[
            c"register",
            c"resolveCallback",
            c"listForSession",
            c"stats",
            c"cancel",
            c"startDetached",
            c"scheduleMessage",
            c"listScheduledMessages",
            c"cancelScheduledMessage",
        ],
        "durable runtime",
    )?;
    check(
        r.get(c"operations")?,
        &[c"list", c"listTasks"],
        "durable runtime",
    )?;
    check(
        d.get(c"waitInjector")?,
        &[c"listForSession", c"stats", c"cancel"],
        "waitInjector",
    )?;
    check(d.get(c"detached")?, &[c"status"], "detached status port")?;
    for k in [
        c"cwdForSession",
        c"resolveCwd",
        c"toWaitDto",
        c"withApiMeta",
        c"requestContext",
        c"v1Error",
    ] {
        check(d, &[k], k.to_str().unwrap())?;
    }
    let owner = fields(
        d,
        &[
            ("deps", d),
            ("specs", L::new(&env, specs)),
            ("delay", L::new(&env, delay)),
            ("subscriptions", map(d)?),
        ],
    )?;
    let mount = function(owner, "mountHostRoutes", 1, 1, |o, a| {
        let app = a[0];
        for k in [c"get", c"post", c"delete"] {
            if !callable(app.optional(k)?)? {
                return Err(
                    o.type_error("[orchestration-routes] Express-compatible app is required")
                );
            }
        }
        if o.get(c"mounted")?.truthy()? {
            return Err(
                error_value(o, "[orchestration-routes] host routes already mounted")?.throw_error(),
            );
        }
        o.set(c"mounted", flag(o, true)?)?;
        for &name in OPERATIONS {
            if name == "user-input-dismiss" && !deps(o)?.get(c"dismissUserInput")?.truthy()? {
                continue;
            }
            if name.starts_with("session-queue") && !scheduler(o)?.truthy()? {
                continue;
            }
            let key = text(o, name)?;
            let spec = o.get(c"specs")?.get_key(key)?;
            let method = call(spec.get(c"method")?, c"toLowerCase", &[])?;
            let scope = fields(
                o,
                &[
                    ("deps", deps(o)?),
                    ("op", key),
                    ("delay", o.get(c"delay")?),
                    ("subscriptions", o.get(c"subscriptions")?),
                ],
            )?;
            app.get_key(method)?.call(
                app,
                &[spec.get(c"path")?, function(scope, "handler", 2, 2, route)?],
            )?;
        }
        undef(o)
    })?;
    Ok(call(
        d.global()?.get(c"Object")?,
        c"freeze",
        &[fields(d, &[("mountHostRoutes", mount)])?],
    )?
    .raw())
}

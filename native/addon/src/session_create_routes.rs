use crate::event_push_ports::util::*;
use napi_derive::napi;
fn trim(v: L<'_>) -> Result<L<'_>> {
    call(fallback(v, "".into())?, c"trim", &[])
}
fn put_if_defined<'a>(to: L<'a>, from: L<'a>, key: &std::ffi::CStr) -> Result<()> {
    let v = from.get(key)?;
    if !v.undefined()? {
        to.set(key, v)?;
    }
    Ok(())
}
fn record_reply<'a>(res: L<'a>, result: L<'a>, terminal: bool) -> Result<L<'a>> {
    if !result.get(c"ok")?.truthy()? {
        return send(
            res,
            Some(400),
            fields(res, &[("error", result.get(c"error")?)])?,
        );
    }
    let session = result.get(c"session")?;
    if !terminal {
        return send(res, None, session);
    }
    let id = res
        .global()?
        .get(c"encodeURIComponent")?
        .call_plain(&[session.get(c"id")?])?;
    send(
        res,
        None,
        copy(session, &[("url", cat(res, &[text(res, "/?id=")?, id])?)])?,
    )
}
fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(p, || {
        let deps = p.get(c"deps")?;
        let req = a[0];
        let res = a[1];
        let body = req.get(c"body")?;
        let dir = get(deps.get(c"directories")?, req.get(c"params")?.get(c"id")?)?;
        if !dir.truthy()? {
            return error(res, 404, "directory not found", false);
        }
        let cli = trim(body.get(c"cli")?)?;
        let kind = trim(body.get(c"kind")?)?;
        let label = fallback(trim(body.get(c"label")?)?, V::Null)?;
        let model = fallback(trim(body.get(c"model")?)?, V::Null)?;
        let raw = body.get(c"provider")?;
        let provider = if raw.undefined()? { raw } else { trim(raw)? };
        let prompt = fallback(trim(body.get(c"rolePrompt")?)?, V::Null)?;
        let mode = fallback(trim(body.get(c"experimentalMode")?)?, V::Null)?;
        let task =
            kind.is_string("chat")? && !mode.truthy()? && deps.get(c"createTask")?.truthy()?;
        let input = if task {
            let input = fields(
                p,
                &[
                    ("dirId", dir.get(c"id")?),
                    ("title", fallback(label, "新任务".into())?),
                    ("cli", fallback(cli, "claude".into())?),
                ],
            )?;
            if model.truthy()? {
                input.set(c"model", model)?;
            }
            if !provider.undefined()? {
                input.set(c"provider", provider)?;
            }
            input
        } else {
            fields(
                p,
                &[
                    ("dir", dir),
                    ("cli", cli),
                    ("kind", kind),
                    ("label", label),
                    ("model", model),
                    ("provider", provider),
                ],
            )?
        };
        for key in [c"providerSelection", c"claudeWorkflow", c"preferSubtasks"] {
            put_if_defined(input, body, key)?;
        }
        for key in [c"effort", c"agent"] {
            input.set(key, with_default(body.get(key)?, null(p)?)?)?;
        }
        if !task || prompt.truthy()? {
            input.set(c"rolePrompt", prompt)?;
        }
        if !task {
            input.set(c"experimentalMode", mode)?;
        }
        put_if_defined(input, body, c"subagent")?;
        let patch = body.get(c"cliAccounts")?;
        if !patch.undefined()? {
            let mut store = deps.get(c"cliKeyAccounts")?;
            let ports = root(p)?;
            if !store.truthy()? {
                store = call(ports, c"sharedStore", &[])?;
            }
            let checked = call(ports, c"mergeAccounts", &[null(p)?, patch, store])?;
            if !checked.get(c"ok")?.truthy()? {
                return send(res, Some(400), pick(checked, &[c"error"])?);
            }
            let value = checked.get(c"value")?;
            if value.truthy()? {
                input.set(c"cliAccounts", value)?;
            }
        }
        if task {
            let mut message = body.get(c"clientMsgId")?;
            if !message.truthy()? {
                message = call(root(p)?, c"uuid", &[])?;
            }
            input.set(c"clientMsgId", message)?;
            let ctx = fields(p, &[("deps", deps), ("res", res)])?;
            return then(call(deps, c"createTask", &[input])?, ctx, |ctx, a| {
                let r = a[0];
                let record = call(ctx.get(c"deps")?, c"getRecord", &[r.get(c"sessionId")?])?;
                send(
                    ctx.get(c"res")?,
                    None,
                    copy(
                        record,
                        &[("taskId", r.get(c"taskId")?), ("url", r.get(c"url")?)],
                    )?,
                )
            });
        }
        input.set(c"persistence", text(p, "required")?)?;
        input.set(c"persistenceSource", text(p, "http.create-session")?)?;
        then(
            call(deps, c"createSessionRecord", &[input])?,
            res,
            |res, a| record_reply(res, a[0], false),
        )
    })
}
fn vendor<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(p, || {
        let deps = p.get(c"deps")?;
        let res = a[1];
        let source = get(deps.get(c"sessions")?, a[0].get(c"params")?.get(c"id")?)?;
        if !source.truthy()? {
            return error(res, 404, "session not found", false);
        }
        let cli = source.get(c"cli")?;
        let spec = call(root(p)?, c"vendor", &[cli])?;
        if !spec.truthy()? {
            return error(
                res,
                400,
                &format!(
                    "cli {} does not use vendor terminal login",
                    s(fallback(cli, "unknown".into())?)?
                ),
                false,
            );
        }
        let dir = get(deps.get(c"directories")?, source.get(c"dirId")?)?;
        if !dir.truthy()? {
            return error(res, 404, "directory not found", false);
        }
        let flow = spec.get(c"loginFlow")?;
        let input = fields(
            p,
            &[
                ("dir", dir),
                ("cli", cli),
                ("kind", text(p, "terminal")?),
                ("label", cat(p, &[spec.get(c"label")?, text(p, " 登录")?])?),
                ("loginFlow", flow),
                ("persistence", text(p, "required")?),
                ("persistenceSource", text(p, "http.vendor-login-terminal")?),
            ],
        )?;
        let ctx = fields(p, &[("deps", deps), ("res", res), ("input", input)])?;
        if callable(deps.get(c"disposeLoginTerminal")?)? {
            then(
                call(deps, c"disposeLoginTerminal", &[flow])?,
                ctx,
                open_terminal,
            )
        } else {
            open_terminal(ctx, &mut [])
        }
    })
}
fn open_terminal<'a>(ctx: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    then(
        call(
            ctx.get(c"deps")?,
            c"createSessionRecord",
            &[ctx.get(c"input")?],
        )?,
        ctx.get(c"res")?,
        |res, a| record_reply(res, a[0], true),
    )
}
fn retired<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(p, || {
        send(
            a[1],
            Some(410),
            fields(
                p,
                &[
                    ("ok", flag(p, false)?),
                    ("code", text(p, "role_sessions_retired")?),
                    (
                        "error",
                        text(
                            p,
                            "Roles are task attachments. Create a task, then attach its roles.",
                        )?,
                    ),
                    ("url", text(p, "/air")?),
                ],
            )?,
        )
    })
}
fn mount<'a>(ports: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let app = a[0];
    let deps = a[1];
    if !callable(app.optional(c"post")?)? || !callable(app.optional(c"put")?)? {
        return Err(app.type_error("[session-create] Express-compatible app is required"));
    }
    if !object(deps)? {
        return Err(deps.type_error("[session-create] dependencies are required"));
    }
    if !callable(deps.get(c"directories")?.optional(c"get")?)? {
        return Err(deps.type_error("[session-create] directories map is required"));
    }
    for name in ["createSessionRecord", "asyncHandler"] {
        if !callable(deps.get_key(text(deps, name)?)?)? {
            return Err(deps.type_error(&format!("[session-create] {name} is required")));
        }
    }
    let sessions = deps.get(c"sessions")?;
    if !callable(sessions.optional(c"get")?)? || !callable(sessions.optional(c"values")?)? {
        return Err(deps.type_error("[session-create] sessions map is required"));
    }
    let get_shell = deps.get(c"getTaskShellHost")?;
    let deps = if callable(get_shell)? {
        copy(
            deps,
            &[
                (
                    "createTask",
                    function(get_shell, "createTask", 1, 1, |get_shell, a| {
                        call(get_shell.call_plain(&[])?, c"createTask", a)
                    })?,
                ),
                (
                    "getRecord",
                    function(sessions, "getRecord", 1, 1, |sessions, a| {
                        call(sessions, c"get", a)
                    })?,
                ),
            ],
        )?
    } else {
        deps
    };
    let state = fields(ports, &[("ports", ports), ("deps", deps)])?;
    for (verb, path, f) in [
        (
            c"post",
            "/api/sessions/:id/vendor-login-terminal",
            vendor as Action,
        ),
        (
            c"put",
            "/api/directories/:id/role-workers/:presetId",
            retired,
        ),
        (c"post", "/api/directories/:id/sessions", create),
    ] {
        let wrapped = call(
            deps,
            c"asyncHandler",
            &[function(state, "sessionRoute", 2, 2, f)?],
        )?;
        call(app, verb, &[text(app, path)?, wrapped])?;
    }
    undef(app)
}
#[napi]
pub fn session_create_routes_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(methods(
        L::new(&env, ports),
        &[("mountSessionCreateRoutes", 2, mount)],
    )?
    .raw())
}

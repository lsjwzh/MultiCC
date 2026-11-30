//! Internal gateway relays for session, account and machine management.
mod accounts;
mod claude;
mod operations;
mod response;
mod session_meta;
mod workspace;

use crate::{captured_response::thrown, event_push_ports::util::*, host_read_routes};
use napi_derive::napi;

fn object_or_empty(value: L<'_>) -> Result<L<'_>> {
    if object(value)? && !value.nullish()? {
        Ok(value)
    } else {
        obj(value)
    }
}

fn invoke_route<'a>(state: L<'a>, body: L<'a>) -> Result<L<'a>> {
    let ports = root(state)?;
    let op = body.get(c"op")?;
    let spec = ports.get(c"ops")?.get_key(string(op)?)?;
    if !spec.truthy()? {
        return ports.get(c"unknown");
    }
    let method = spec.get(c"method")?;
    let path = spec.get(c"path")?;
    let handler = get(
        state.get(c"handlers")?,
        cat(state, &[method, text(state, " ")?, path])?,
    )?;
    if !callable(handler)? {
        return ports.get(c"unknown");
    }
    let params = obj(state)?;
    spec.get(c"params")?
        .for_each(|key| params.set_key(key, body.get_key(key)?))?;
    let accounts = ports.get(c"account")?.is_true()?;
    let share = ports.get(c"share")?.is_true()?;
    let req = fields(
        state,
        &[
            ("method", method),
            ("path", path),
            ("params", params),
            (
                "query",
                if accounts {
                    obj(state)?
                } else {
                    object_or_empty(body.get(c"query")?)?
                },
            ),
            (
                "body",
                with_default(
                    body.get(c"body")?,
                    if accounts { obj(state)? } else { null(state)? },
                )?,
            ),
        ],
    )?;
    let headers = if share {
        object_or_empty(body.get(c"headers")?)?
    } else {
        obj(state)?
    };
    req.set(c"headers", headers)?;
    if share {
        let url = body.get(c"originalUrl")?;
        req.set(
            c"originalUrl",
            if url.kind()? == sys::ValueType::napi_string {
                url
            } else {
                path
            },
        )?;
        req.set(c"protocol", text(req, "http")?)?;
        req.set(
            c"get",
            function(headers, "get", 1, 1, |h, a| {
                h.get_key(call(string(a[0])?, c"toLowerCase", &[])?)
            })?,
        )?;
        if op.is_string("machines-connection-delete")? {
            call(state.get(c"machines")?, c"authorize", &[req])?;
        }
    } else {
        req.set(c"get", function(state, "get", 0, 0, |s, _| undef(s))?)?;
    }
    let task = async_result(state, || response::run(handler, req, share))?;
    recover(task, state, |_, a| thrown(a[0]))
}

fn bind<'a>(state: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    let ports = root(state)?;
    let family = s(ports.get(c"family")?)?;
    let app = args[0];
    if !callable(app.optional(c"post")?)? {
        return Err(state.type_error(&format!("[{family}-host] Express app is required")));
    }
    let allow = or(
        default_object(args[1])?.get(c"isLocal")?,
        ports.get(c"isLocal")?,
    )?;
    let handler = function(state, "handleCapturedRoute", 2, 2, |state, args| {
        let frame = copy(
            state,
            &[
                ("res", args[1]),
                ("body", host_read_routes::object_body(args[0])?),
            ],
        )?;
        let work = then(undef(state)?, frame, |s, _| {
            invoke_route(s, s.get(c"body")?)
        })?;
        let ok = function(frame, "reply", 1, 1, |s, a| {
            let res = s.get(c"res")?;
            if a[0].equals(root(s)?.get(c"unknown")?)? {
                return error(res, 400, "unknown host operation", false);
            }
            send(
                res,
                None,
                fields(
                    res,
                    &[
                        ("ok", flag(res, true)?),
                        ("value", with_default(a[0], null(res)?)?),
                    ],
                )?,
            )
        })?;
        let fail = function(frame, "failed", 1, 1, |s, a| {
            let family = root(s)?.get(c"family")?;
            let op = s.get(c"body")?.get(c"op")?;
            let detail = or(a[0].optional(c"message")?, a[0])?;
            log(
                s.global()?.get(c"console")?,
                c"error",
                &[cat(
                    s,
                    &[
                        text(s, "[")?,
                        family,
                        text(s, "-host] ")?,
                        string(op)?,
                        text(s, " failed: ")?,
                        string(detail)?,
                    ],
                )?],
            )?;
            error(s.get(c"res")?, 500, "internal_error", false)
        })?;
        call(work, c"then", &[ok, fail])
    })?;
    host_read_routes::register(app, &s(ports.get(c"path")?)?, allow, handler)
}

fn create<'a>(ports: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    let handlers = map(ports)?;
    let app = call(ports, c"createCaptureApp", &[handlers])?;
    let state = fields(ports, &[("ports", ports), ("handlers", handlers)])?;
    if ports.get(c"share")?.is_true()? {
        let deps = default_object(args[0])?;
        let express = deps.get(c"express")?;
        if !callable(express.optional(c"json")?)? {
            return Err(ports.type_error("[share-machines-host] express is required"));
        }
        let machines = deps.get(c"machines")?;
        if !callable(machines.optional(c"mount")?)? || !callable(machines.optional(c"authorize")?)?
        {
            return Err(ports.type_error("[share-machines-host] machines runtime is required"));
        }
        for (key, label) in [(c"share", "share"), (c"workspaces", "workspace")] {
            let v = deps.get(key)?;
            if v.nullish()? || !object(v)? {
                return Err(ports.type_error(&format!(
                    "[share-machines-host] {label} route dependencies are required"
                )));
            }
        }
        state.set(c"machines", machines)?;
        call(machines, c"mount", &[app, express])?;
        call(ports, c"mountShareRoutes", &[app, deps.get(c"share")?])?;
        workspace::mount(ports, &mut [app, deps.get(c"workspaces")?])?;
    }
    fields(
        ports,
        &[
            ("app", app),
            ("mountRoute", function(state, "mountRoute", 1, 2, bind)?),
        ],
    )
}

#[napi]
pub fn captured_routes_api(
    env: Env,
    ports: Unknown<'_>,
    family: String,
) -> Result<sys::napi_value> {
    let ports = L::new(&env, ports);
    let (table, name) = match family.as_str() {
        "session-routes" => (operations::SESSION, "createSessionRoutesHost"),
        "account-routes" => (operations::ACCOUNT, "createAccountRoutesHost"),
        "share-machines" => (operations::SHARE, "createShareMachinesHost"),
        _ => return Err(ports.type_error("unknown captured route family")),
    };
    let ops = obj(ports)?;
    for &(op, verb, path, params) in table {
        ops.set_key(
            text(ports, op)?,
            fields(
                ports,
                &[
                    ("method", text(ports, verb)?),
                    ("path", text(ports, path)?),
                    ("params", strings(ports, params)?),
                ],
            )?,
        )?;
    }
    let path = text(ports, &format!("/api/__host/{family}"))?;
    ports.set(c"path", path)?;
    ports.set(c"family", text(ports, &family)?)?;
    ports.set(c"share", flag(ports, family == "share-machines")?)?;
    ports.set(c"account", flag(ports, family == "account-routes")?)?;
    ports.set(c"ops", ops)?;
    ports.set(c"unknown", ports.global()?.get(c"Symbol")?.call_plain(&[])?)?;
    let api = fields(
        ports,
        &[
            ("HOST_PATH", path),
            ("OPS", ops),
            (name, function(ports, name, 0, 1, create)?),
        ],
    )?;
    if family == "account-routes" {
        accounts::install(ports, api)?;
    }
    if family == "session-routes" {
        api.set(
            c"createSessionMetaRuntime",
            function(
                ports,
                "createSessionMetaRuntime",
                1,
                1,
                session_meta::create,
            )?,
        )?;
    }
    if family == "share-machines" {
        api.set(
            c"buildOverview",
            function(ports, "buildOverview", 1, 1, workspace::overview)?,
        )?;
        api.set(
            c"mountWorkspaceRoutes",
            function(ports, "mountWorkspaceRoutes", 2, 2, workspace::mount)?,
        )?;
    }
    Ok(api.raw())
}

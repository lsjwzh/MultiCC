//! Local process facts used by the gateway's health, metrics and repo-operation routes.
use crate::host_api::*;
use napi_derive::napi;
use std::ffi::CStr;

const HOST_PATH: &str = "/api/__host/server-core";

fn metric_table(rendered: L<'_>) -> Result<L<'_>> {
    let table = fields(rendered, &[])?;
    let lines = call(rendered, c"split", &[text(rendered, "\n")?])?;
    lines.for_each(|line| {
        if !line.truthy()? {
            return Ok(());
        }
        let space = call(line, c"indexOf", &[text(line, " ")?])?.number()?;
        let name = if space < 0. {
            line
        } else {
            call(line, c"slice", &[num(line, 0.)?, num(line, space)?])?
        };
        let label = fold_string(name)?;
        if label.is_empty()
            || !label.bytes().enumerate().all(|(i, c)| {
                c == b'_' || c == b':' || c.is_ascii_alphabetic() || (i > 0 && c.is_ascii_digit())
            })
        {
            return Err(
                line.type_error(&format!("[server-core-host] invalid metric name: {label}"))
            );
        }
        if space >= 0. {
            let n = call(line, c"slice", &[num(line, space + 1.)?])?.number()?;
            if n.is_finite() {
                table.set_key(name, num(line, n)?)?;
            }
        }
        Ok(())
    })?;
    Ok(table)
}

fn health(s: L<'_>) -> Result<L<'_>> {
    let details = s.catch(|| s.get(c"readinessDetails")?.call_plain(&[]))?;
    let checks = match details {
        Some(v) if object(v)? => v,
        _ => null(s)?,
    };
    let seconds = s.get(c"uptime")?.call_plain(&[])?.number()?.floor();
    fields(
        s,
        &[
            ("ok", flag(s, true)?),
            ("uptimeSeconds", num(s, seconds)?),
            (
                "ready",
                flag(s, s.get(c"isReady")?.call_plain(&[])?.truthy()?)?,
            ),
            ("checks", checks),
        ],
    )
}

fn metrics(s: L<'_>) -> Result<L<'_>> {
    let runtime = s.get(c"getOrchestrationRuntime")?.call_plain(&[])?;
    let waits = call(s.get(c"waitInjector")?, c"stats", &[])?;
    let owner = s
        .get(c"ports")?
        .get(c"chatSessionsOwner")?
        .call_plain(&[s.get(c"chatSessions")?])?;
    let active = call(owner, c"chatActiveTurns", &[s.get(c"isStreamBusy")?])?;
    let extra = spread(s.get(c"eventLoopMetrics")?.call_plain(&[])?)?;
    extra.set(c"multicc_active_turns", active)?;
    extra.set(
        c"multicc_ws_clients",
        s.get(c"wss")?.get(c"clients")?.get(c"size")?,
    )?;
    extra.set(
        c"multicc_git_queue_depth",
        s.get(c"gitQueueDepth")?.call_plain(&[])?,
    )?;
    let pending = if runtime.truthy()? {
        call(runtime, c"pendingCount", &[])?
    } else {
        num(s, 0.)?
    };
    let active_waits = s
        .get(c"ports")?
        .get(c"add")?
        .call_plain(&[waits.get(c"waits")?, pending])?;
    extra.set(c"multicc_active_waits", active_waits)?;
    if !runtime.nullish()? {
        let store = runtime.get(c"store")?;
        let read = store.get(c"metrics")?;
        if !read.nullish()? {
            extra.spread_from(read.call(store, &[])?)?;
        }
    }
    extra.set(
        c"multicc_ready",
        num(
            s,
            if s.get(c"isReady")?.call_plain(&[])?.truthy()? {
                1.
            } else {
                0.
            },
        )?,
    )?;
    metric_table(call(s.get(c"metrics")?, c"render", &[extra])?)
}

fn handle<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let [req, res] = [a[0], a[1]];
    if !s.get(c"isLocal")?.call_plain(&[req])?.truthy()? {
        return error(res, 404, "not found", false);
    }
    let body = req.get(c"body")?;
    let operation = if object(body)? && !body.is_array()? {
        body.get(c"op")?.string()?
    } else {
        None
    };
    let value = match operation.map(|v| v.to_string_lossy()).as_deref() {
        Some("health") => health(s)?,
        Some("metrics") => fields(s, &[("ok", flag(s, true)?), ("metrics", metrics(s)?)])?,
        Some("repoOperation") => {
            let id = body.get(c"operationId")?;
            let id = if id.kind()? == sys::ValueType::napi_string {
                id
            } else {
                text(s, "")?
            };
            let op = call(s.get(c"defaultRepoActor")?, c"status", &[id])?;
            fields(
                s,
                &[
                    ("ok", flag(s, true)?),
                    ("operation", fallback(op, V::Null)?),
                ],
            )?
        }
        _ => return error(res, 400, "unknown host operation", false),
    };
    call(res, c"json", &[value])
}

fn mount<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let app = a[0];
    if !callable(app.optional(c"post")?)? {
        return Err(p.type_error("[server-core-host] Express-compatible app is required"));
    }
    let opts = default_object(a[1])?;
    let s = fields(p, &[("ports", p)])?;
    let required_method = |key: &CStr, method: &CStr, message: &str| -> Result<()> {
        let v = opts.get(key)?;
        if !callable(v.optional(method)?)? {
            return Err(p.type_error(&format!("[server-core-host] {message} is required")));
        }
        s.set(key, v)
    };
    let required_fn = |key: &CStr, v: L<'a>| -> Result<()> {
        if !callable(v)? {
            return Err(p.type_error(&format!(
                "[server-core-host] {} must be a function",
                key.to_string_lossy()
            )));
        }
        s.set(key, v)
    };
    required_method(c"metrics", c"render", "metrics.render")?;
    required_fn(c"eventLoopMetrics", opts.get(c"eventLoopMetrics")?)?;
    required_method(c"chatSessions", c"get", "chatSessions table")?;
    required_fn(c"isStreamBusy", opts.get(c"isStreamBusy")?)?;
    let wss = opts.get(c"wss")?;
    if wss.optional(c"clients")?.optional(c"size")?.kind()? != sys::ValueType::napi_number {
        return Err(p.type_error("[server-core-host] wss.clients is required"));
    }
    s.set(c"wss", wss)?;
    required_fn(c"gitQueueDepth", opts.get(c"gitQueueDepth")?)?;
    required_method(c"waitInjector", c"stats", "waitInjector.stats")?;
    for key in [c"getOrchestrationRuntime", c"isReady", c"readinessDetails"] {
        required_fn(key, opts.get(key)?)?;
    }
    let uptime = opts.get(c"uptime")?;
    required_fn(
        c"uptime",
        if uptime.truthy()? {
            uptime
        } else {
            p.get(c"uptime")?
        },
    )?;
    required_method(c"defaultRepoActor", c"status", "defaultRepoActor.status")?;
    let local = opts.get(c"isLocal")?;
    s.set(
        c"isLocal",
        if local.truthy()? {
            local
        } else {
            p.get(c"isLocal")?
        },
    )?;
    call(
        app,
        c"post",
        &[
            text(p, HOST_PATH)?,
            function(s, "serverCoreHost", 2, 2, handle)?,
        ],
    )?;
    undef(p)
}

#[napi]
pub fn server_core_host_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let api = defaulted_methods(
        p,
        &[
            ("mountServerCoreHostRoute", 1, 2, mount),
            ("tableFromRender", 1, 1, |_, a| metric_table(a[0])),
        ],
    )?;
    api.set(c"HOST_PATH", text(p, HOST_PATH)?)?;
    Ok(api.raw())
}

//! Per-request timer lifetime across HTTP/1, HTTP/2 and early downstream close.
use crate::{
    host_methods::{arg, env, function},
    route_response::*,
};
use napi_derive::napi;

fn end<'a>(p: L<'a>, request: L<'a>) -> Result<L<'a>> {
    let pending = p.get(c"pending")?;
    let watch = call(pending, c"get", &[request])?;
    if watch.truthy()? {
        watch.set(c"active", flag(p, false)?)?;
        call(watch.get(c"timer")?, c"cancel", &[])?;
        for event in ["close", "finish"] {
            call(
                watch.get(c"response")?,
                c"removeListener",
                &[text(p, event)?, watch.get(c"done")?],
            )?;
        }
        call(pending, c"delete", &[request])?;
    }
    p.from_value(&V::Undefined)
}
#[napi]
pub fn model_connect_timers(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    p.set(c"pending", p.global()?.get(c"WeakMap")?.construct(&[])?)?;
    Ok(fields(
        p,
        &[
            ("end", function(p, "end", 1, 1, |p, a| end(p, a[0]))?),
            (
                "begin",
                function(p, "begin", 2, 2, |p, a| {
                    let (request, ctx) = (a[0], a[1]);
                    let ms = ctx
                        .optional(c"attempt")?
                        .optional(c"connectTimeoutMs")?
                        .explicit_number()?;
                    let stall = ctx.optional(c"stall")?;
                    if !request.truthy()?
                        || stall.nullish()?
                        || !call(stall, c"isArmed", &[])?.truthy()?
                        || !(ms > 0.)
                    {
                        return p.from_value(&V::Undefined);
                    }
                    end(p, request)?;
                    let res = ctx.get(c"response")?;
                    let w = fields(
                        p,
                        &[
                            ("ports", p),
                            ("request", request),
                            ("stall", stall),
                            ("response", res),
                            ("active", flag(p, true)?),
                        ],
                    )?;
                    let done = function(w, "connectionSettled", 0, 0, |w, _| {
                        end(w.get(c"ports")?, w.get(c"request")?)
                    })?;
                    let timeout = function(w, "connectionTimeout", 0, 0, |w, _| {
                        if w.get(c"active")?.truthy()? {
                            end(w.get(c"ports")?, w.get(c"request")?)?;
                            call(w.get(c"stall")?, c"connectTimeout", &[])?;
                        }
                        w.from_value(&V::Undefined)
                    })?;
                    w.set(c"done", done)?;
                    w.set(c"timer", call(p, c"schedule", &[timeout, num(p, ms)?])?)?;
                    for event in ["close", "finish"] {
                        call(res, c"once", &[text(p, event)?, done])?;
                    }
                    call(p.get(c"pending")?, c"set", &[request, w])?;
                    p.from_value(&V::Undefined)
                })?,
            ),
        ],
    )?
    .raw())
}

fn timers(state: L<'_>) -> Result<L<'_>> {
    let current = state.get(c"timers")?;
    if !current.undefined()? {
        return Ok(current);
    }
    let ports = fields(state, &[("schedule", state.get(c"schedule")?)])?;
    let owner = L::from_raw(state.env(), model_connect_timers(env(state), arg(ports)?)?);
    state.set(c"timers", owner)?;
    Ok(owner)
}

fn store(state: L<'_>) -> Result<L<'_>> {
    call(state.get(c"scope")?, c"getStore", &[])
}

fn watch_socket<'a>(state: L<'a>, request: L<'a>, socket: L<'a>) -> Result<L<'a>> {
    if !socket.get(c"connecting")?.truthy()? {
        return state.from_value(&V::Undefined);
    }
    call(timers(state)?, c"begin", &[request, store(state)?])?;
    let connected = if socket.get(c"encrypted")?.truthy()? {
        "secureConnect"
    } else {
        "connect"
    };
    let connected = text(state, connected)?;
    let context = fields(
        state,
        &[
            ("state", state),
            ("request", request),
            ("socket", socket),
            ("connected", connected),
            ("done", state.from_value(&V::Undefined)?),
        ],
    )?;
    let done = function(context, "connectionSettled", 0, 0, |ctx, _| {
        call(timers(ctx.get(c"state")?)?, c"end", &[ctx.get(c"request")?])?;
        let socket = ctx.get(c"socket")?;
        let done = ctx.get(c"done")?;
        for event in [
            ctx.get(c"connected")?,
            text(ctx, "error")?,
            text(ctx, "close")?,
        ] {
            call(socket, c"removeListener", &[event, done])?;
        }
        ctx.from_value(&V::Undefined)
    })?;
    context.set(c"done", done)?;
    for event in [connected, text(state, "error")?, text(state, "close")?] {
        call(socket, c"once", &[event, done])?;
    }
    state.from_value(&V::Undefined)
}

fn observe_http<'a>(state: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let request = a[0].get(c"request")?;
    let stall = store(state)?.optional(c"stall")?;
    if stall.nullish()? || !call(stall, c"isArmed", &[])?.truthy()? {
        return state.from_value(&V::Undefined);
    }
    let context = fields(state, &[("state", state), ("request", request)])?;
    let end = function(context, "end", 0, 0, |ctx, _| {
        call(timers(ctx.get(c"state")?)?, c"end", &[ctx.get(c"request")?])
    })?;
    if request.get(c"socket")?.truthy()? {
        watch_socket(state, request, request.get(c"socket")?)?;
    } else {
        let on_socket = function(context, "watchSocket", 1, 1, |ctx, socket| {
            watch_socket(ctx.get(c"state")?, ctx.get(c"request")?, socket[0])
        })?;
        call(request, c"once", &[text(state, "socket")?, on_socket])?;
    }
    for event in ["error", "close"] {
        call(request, c"once", &[text(state, event)?, end])?;
    }
    state.from_value(&V::Undefined)
}

#[napi]
pub fn model_connect_watch_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let channel = p.get(c"channel")?;
    let state = fields(
        p,
        &[
            ("scope", p.get(c"AsyncLocalStorage")?.construct(&[])?),
            ("schedule", p.get(c"schedule")?),
            ("timers", p.from_value(&V::Undefined)?),
        ],
    )?;
    let subscribe = |name, callback| {
        call(
            channel.call_plain(&[text(p, name)?])?,
            c"subscribe",
            &[callback],
        )
    };
    subscribe(
        "undici:request:create",
        function(state, "beginRequest", 1, 1, |state, a| {
            let request = a[0].get(c"request")?;
            if store(state)?.truthy()? {
                call(timers(state)?, c"begin", &[request, store(state)?])?;
            }
            state.from_value(&V::Undefined)
        })?,
    )?;
    // HTTP/2 skips sendHeaders. Both transports publish bodySent or headers.
    let settled = function(state, "settleRequest", 1, 1, |state, a| {
        let request = a[0].get(c"request")?;
        let owner = state.get(c"timers")?;
        if !owner.undefined()? {
            call(owner, c"end", &[request])?;
        }
        state.from_value(&V::Undefined)
    })?;
    for name in [
        "undici:client:sendHeaders",
        "undici:request:bodySent",
        "undici:request:headers",
        "undici:request:error",
    ] {
        subscribe(name, settled)?;
    }
    subscribe(
        "http.client.request.start",
        function(state, "observeHttp", 1, 1, observe_http)?,
    )?;
    let run = function(state, "withModelConnectWatch", 2, 2, |state, a| {
        call(state.get(c"scope")?, c"run", a)
    })?;
    Ok(fields(state, &[("withModelConnectWatch", run)])?.raw())
}

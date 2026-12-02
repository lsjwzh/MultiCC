//! Connection ownership and PROXY v1 handoff, with Node supplying the sockets.
use crate::{host_api::*, js_iteration::IteratorRecord};
use napi_derive::napi;

fn port<'a>(v: L<'a>, key: &std::ffi::CStr, args: &[L<'a>]) -> Result<L<'a>> {
    v.get(c"ports")?.get(key)?.call_plain(args)
}

fn clear_header_timer(p: L<'_>) -> Result<()> {
    port(p.get(c"state")?, c"clearTimeout", &[p.get(c"timer")?])?;
    Ok(())
}

fn forget(p: L<'_>) -> Result<()> {
    let socket = p.get(c"socket")?;
    let state = p.get(c"state")?;
    call(state.get(c"sockets")?, c"delete", &[socket])?;
    call(state.get(c"awaiting")?, c"delete", &[socket])?;
    Ok(())
}

fn transfer_peer<'a>(p: L<'a>, socket: L<'a>, peer: L<'a>) -> Result<()> {
    let object = p.global()?.get(c"Object")?;
    call(object, c"entries", &[peer])?.for_each(|entry| {
        let descriptor = fields(
            p,
            &[
                ("value", entry.element(1)?),
                ("enumerable", flag(p, true)?),
                ("configurable", flag(p, true)?),
                ("writable", flag(p, false)?),
            ],
        )?;
        call(
            object,
            c"defineProperty",
            &[socket, entry.element(0)?, descriptor],
        )?;
        Ok(())
    })
}

fn on_data<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let chunk = a[0];
    let result = call(p.get(c"reader")?, c"feed", &[chunk, null(p)?])?;
    if result.kind()? == sys::ValueType::napi_null {
        return undef(p);
    }
    let socket = p.get(c"socket")?;
    call(
        socket,
        c"removeListener",
        &[text(p, "data")?, p.get(c"onData")?],
    )?;
    clear_header_timer(p)?;
    if !result.truthy()? {
        return call(socket, c"destroy", &[]);
    }
    call(socket, c"pause", &[])?;
    let offset = result.get(c"offset")?;
    if chunk.get(c"length")?.number()? > offset.number()? {
        call(socket, c"unshift", &[call(chunk, c"subarray", &[offset])?])?;
    }
    transfer_peer(p, socket, result.get(c"peer")?)?;
    let state = p.get(c"state")?;
    call(state.get(c"awaiting")?, c"delete", &[socket])?;
    call(
        state.get(c"http")?,
        c"emit",
        &[text(p, "connection")?, socket],
    )?;
    call(socket, c"resume", &[])?;
    undef(p)
}

fn accepted<'a>(state: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let socket = a[0];
    let ports = state.get(c"ports")?;
    let owner = fields(
        state,
        &[
            ("state", state),
            ("socket", socket),
            ("reader", ports.get(c"Reader")?.construct(&[])?),
        ],
    )?;
    call(state.get(c"sockets")?, c"add", &[socket])?;
    call(state.get(c"awaiting")?, c"add", &[socket])?;
    let deadline = function(socket, "headerDeadline", 0, 0, |socket, _| {
        call(socket, c"destroy", &[])
    })?;
    let timer = port(
        state,
        c"setTimeout",
        &[deadline, ports.get(c"headerTimeoutMs")?],
    )?;
    call(timer, c"unref", &[])?;
    owner.set(c"timer", timer)?;
    let closed = function(owner, "socketClosed", 0, 0, |p, _| {
        clear_header_timer(p)?;
        forget(p)?;
        undef(p)
    })?;
    call(socket, c"once", &[text(state, "close")?, closed])?;
    call(
        socket,
        c"on",
        &[
            text(state, "error")?,
            function(owner, "socketError", 0, 0, |p, _| undef(p))?,
        ],
    )?;
    let data = function(owner, "onData", 1, 1, on_data)?;
    owner.set(c"onData", data)?;
    call(socket, c"on", &[text(state, "data")?, data])?;
    call(socket, c"resume", &[])?;
    undef(state)
}

fn close_listener<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let done = if callable(a[0])? {
        a[0]
    } else {
        function(p, "ignoreClose", 0, 0, |p, _| undef(p))?
    };
    let process = p.get(c"ports")?.get(c"process")?;
    if p.get(c"closing")?.truthy()? {
        let error = error_value(p, "Server is not running")?;
        error.set(c"code", text(p, "ERR_SERVER_NOT_RUNNING")?)?;
        call(process, c"nextTick", &[done, error])?;
        return undef(p);
    }
    p.set(c"closing", flag(p, true)?)?;
    IteratorRecord::open(
        p.get(c"awaiting")?,
        c"awaiting sockets are not iterable",
        || p.global()?.get(c"Symbol")?.get(c"iterator"),
    )?
    .for_each(|socket| {
        call(socket, c"destroy", &[])?;
        Ok(())
    })?;
    let listener = p.get(c"listener")?;
    if !listener.get(c"listening")?.truthy()? {
        call(process, c"nextTick", &[done])?;
        return undef(p);
    }
    call(
        listener,
        c"close",
        &[function(done, "afterListenerClose", 0, 0, |done, _| {
            done.call_plain(&[])
        })?],
    )?;
    let http = p.get(c"http")?;
    let close_idle = http.get(c"closeIdleConnections")?;
    if !close_idle.nullish()? {
        close_idle.call(http, &[])?;
    }
    undef(p)
}

fn failed<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let ports = p.get(c"ports")?;
    let error = a[0];
    let context = fields(
        p,
        &[
            ("host", p.get(c"host")?),
            ("port", ports.get(c"port")?),
            ("error", error.get(c"message")?),
            ("code", error.get(c"code")?),
        ],
    )?;
    call(
        ports.get(c"logger")?,
        c"error",
        &[text(p, "gateway_child_listen_failed")?, context],
    )?;
    let status = if error.get(c"code")?.is_string("EADDRINUSE")? {
        75.
    } else {
        1.
    };
    call(ports.get(c"process")?, c"exit", &[num(p, status)?])?;
    undef(p)
}

fn listening<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let ports = p.get(c"ports")?;
    call(p.get(c"http")?, c"emit", &[text(p, "listening")?])?;
    let context = fields(
        p,
        &[
            ("host", p.get(c"host")?),
            ("port", ports.get(c"port")?),
            ("protocol", ports.get(c"protocol")?),
        ],
    )?;
    call(
        ports.get(c"logger")?,
        c"info",
        &[text(p, "gateway_child_listening")?, context],
    )?;
    let callback = ports.get(c"onListening")?;
    if callable(callback)? {
        callback.call_plain(&[])?;
    }
    undef(p)
}

fn getter<'a>(p: L<'a>, object: L<'a>, key: &str, get: L<'a>) -> Result<()> {
    let descriptor = fields(
        p,
        &[
            ("enumerable", flag(p, true)?),
            ("configurable", flag(p, true)?),
            ("get", get),
        ],
    )?;
    call(
        p.global()?.get(c"Object")?,
        c"defineProperty",
        &[object, text(p, key)?, descriptor],
    )?;
    Ok(())
}

#[napi]
pub fn gateway_listen_behind(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let port_value = p.get(c"port")?;
    let valid = port_value
        .number_value()?
        .is_some_and(|v| v.fract() == 0. && (1. ..=65535.).contains(&v));
    if !valid {
        call(
            p.get(c"logger")?,
            c"error",
            &[
                text(p, "gateway_child_internal_port_invalid")?,
                fields(p, &[("port", port_value)])?,
            ],
        )?;
        call(p.get(c"process")?, c"exit", &[num(p, 1.)?])?;
    }
    let ctor = p.global()?.get(c"Set")?;
    let http = p.get(c"httpServer")?;
    let host = text(p, "127.0.0.1")?;
    let state = fields(
        p,
        &[
            ("ports", p),
            ("http", http),
            ("host", host),
            ("sockets", ctor.construct(&[])?),
            ("awaiting", ctor.construct(&[])?),
            ("closing", flag(p, false)?),
        ],
    )?;
    let listener = call(
        p.get(c"net")?,
        c"createServer",
        &[
            fields(p, &[("pauseOnConnect", flag(p, true)?)])?,
            function(state, "acceptGatewaySocket", 1, 1, accepted)?,
        ],
    )?;
    state.set(c"listener", listener)?;
    getter(
        state,
        http,
        "listening",
        function(state, "listening", 0, 0, |p, _| {
            let listening = p.get(c"listener")?.get(c"listening")?;
            if listening.truthy()? {
                flag(p, !p.get(c"closing")?.truthy()?)
            } else {
                Ok(listening)
            }
        })?,
    )?;
    http.assign(
        c"address",
        function(listener, "address", 0, 0, |listener, _| {
            call(listener, c"address", &[])
        })?,
    )?;
    http.assign(c"close", function(state, "close", 1, 1, close_listener)?)?;
    call(
        listener,
        c"once",
        &[
            text(p, "error")?,
            function(state, "listenerError", 1, 1, failed)?,
        ],
    )?;
    call(
        listener,
        c"listen",
        &[
            port_value,
            host,
            function(state, "gatewayListening", 0, 0, listening)?,
        ],
    )?;
    let facade = fields(state, &[("listener", listener)])?;
    getter(
        state,
        facade,
        "port",
        function(listener, "port", 0, 0, |listener, _| {
            let bound = call(listener, c"address", &[])?;
            if bound.truthy()? {
                bound.get(c"port")
            } else {
                Ok(bound)
            }
        })?,
    )?;
    facade.set(
        c"close",
        function(http, "close", 1, 1, |http, a| {
            call(http, c"close", &[a[0]])?;
            undef(http)
        })?,
    )?;
    facade.set(
        c"connectionCount",
        function(
            state.get(c"sockets")?,
            "connectionCount",
            0,
            0,
            |sockets, _| sockets.get(c"size"),
        )?,
    )?;
    Ok(facade.raw())
}

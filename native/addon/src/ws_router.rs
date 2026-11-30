//! Connection lifecycle and dispatch for the desktop WebSocket host.
//! The same listener handles physical sockets and the gateway's virtual sockets.
mod admission;
mod terminal;

use crate::host_api::*;
use napi_derive::napi;
use std::ffi::CStr;

fn dep<'a>(s: L<'a>, name: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    s.get(c"deps")?.get(name)?.call_plain(args)
}
fn port<'a>(s: L<'a>, name: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    s.get(c"ports")?.get(name)?.call_plain(args)
}
fn query<'a>(url: L<'a>, key: &str) -> Result<L<'a>> {
    call(url.get(c"searchParams")?, c"get", &[text(url, key)?])
}
fn optional_call<'a>(receiver: L<'a>, method: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    let method = receiver.optional(method)?;
    if method.nullish()? {
        undef(receiver)
    } else {
        method.call(receiver, args)
    }
}
fn send_frame<'a>(s: L<'a>, ws: L<'a>, kind: &str, data: &[(&str, L<'a>)]) -> Result<L<'a>> {
    let frame = fields(ws, &[("type", text(ws, kind)?)])?;
    for &(key, value) in data {
        frame.set_key(text(ws, key)?, value)?;
    }
    dep(s, c"sendWs", &[ws, frame])
}
fn set_listener<'a>(target: L<'a>, event: &str, callback: L<'a>, once: bool) -> Result<()> {
    call(
        target,
        if once { c"once" } else { c"on" },
        &[text(target, event)?, callback],
    )?;
    Ok(())
}

fn close_event<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let ws = s.get(c"ws")?;
    let host = s.get(c"host")?;
    let id = s.get(c"id")?;
    let stats = if s.get(c"nativeSocket")?.is_true()? {
        optional_call(s.get(c"workspace")?, c"socketStats", &[ws])?
    } else {
        undef(s)?
    };
    let record = s
        .catch(|| call(host, c"detach", &[id, s.get(c"transport")?]))?
        .unwrap_or(null(s)?);
    call(s.get(c"registry")?, c"delete", &[id])?;
    let native = stats.truthy()?;
    let timed_out = if native {
        stats.get(c"timedOut")?
    } else {
        record.optional(c"timedOut")?
    };
    let missed = if native {
        stats.get(c"missedPongs")?
    } else {
        let missed = record.optional(c"missedPongs")?;
        if missed.nullish()? {
            num(s, 0.)?
        } else {
            missed
        }
    };
    let log = spread(s.get(c"fields")?)?;
    log.set(c"correlationId", ws.get(c"_correlationId")?)?;
    log.set(c"code", a[0])?;
    log.set(c"reason", call(a[1], c"toString", &[])?)?;
    let elapsed = port(s, c"now", &[])?.number()? - s.get(c"connectedAt")?.number()?;
    log.set(c"durationMs", num(s, elapsed.max(0.))?)?;
    log.set(
        c"wasClean",
        flag(
            s,
            ws.get(c"_closeFrameReceived")?.is_true()? && ws.get(c"_closeFrameSent")?.is_true()?,
        )?,
    )?;
    log.set(c"heartbeatTimedOut", flag(s, timed_out.is_true()?)?)?;
    log.set(c"missedPongs", missed)?;
    call(
        s.get(c"deps")?.get(c"logger")?,
        c"info",
        &[text(s, "ws_connection_closed")?, log],
    )
}

fn connect<'a>(router: L<'a>, ws: L<'a>, req: L<'a>, url: L<'a>) -> Result<L<'a>> {
    let d = router.get(c"deps")?;
    let workspace = d.get(c"workspaceRuntime")?;
    let native = optional_call(workspace, c"ownsSocket", &[url])?.is_true()?;
    let path = url.get(c"pathname")?;
    let pathname = fold_string(path)?;
    let session_id = match pathname.as_str() {
        "/ws/chat" => query(url, "session")?,
        "/ws/voice" | "/ws/tts" | "/ws/workspace" | "/ws/meta" | "/ws/aux" => null(ws)?,
        _ => query(url, "id")?,
    };
    let dir_id = if pathname == "/ws/workspace" {
        query(url, "dirId")?
    } else {
        null(ws)?
    };
    let fields = fields(
        ws,
        &[
            ("connectionId", port(router, c"uuid", &[])?),
            ("path", path),
            ("sessionId", session_id),
            ("directoryId", dir_id),
        ],
    )?;
    let clock = port(router, c"now", &[])?;
    let host = router.get(c"host")?;
    let native = flag(ws, native)?;
    let id = call(host, c"attach", &[ws, fields, native, clock])?;
    port(router, c"identify", &[ws, id])?;
    let s = spread(router)?;
    for (key, value) in [
        (c"ws", ws),
        (c"workspace", workspace),
        (c"fields", fields),
        (c"connectedAt", clock),
        (c"id", id),
        (c"nativeSocket", native),
    ] {
        s.set(key, value)?;
    }
    set_listener(
        ws,
        "pong",
        function(s, "pong", 0, 0, |s, _| {
            s.catch(|| call(s.get(c"host")?, c"onPong", &[s.get(c"id")?]))?;
            undef(s)
        })?,
        false,
    )?;
    set_listener(ws, "close", function(s, "close", 2, 2, close_event)?, true)?;
    if !admission::admit(s, req, url)? {
        return undef(s);
    }
    match pathname.as_str() {
        "/ws/chat" => dep(s, c"handleChatWs", &[ws, req, url]),
        "/ws/voice" => call(d.get(c"voiceAsr")?, c"handleVoiceWs", &[ws, req, url]),
        "/ws/tts" => call(d.get(c"ttsService")?, c"handleTtsWs", &[ws, req]),
        "/ws/workspace" => call(workspace, c"attachWorkspace", &[ws, url, fields]),
        "/ws/meta" => call(workspace, c"attachMeta", &[ws, url, fields]),
        "/ws/aux" => {
            let queue = d.get(c"auxQueue")?;
            call(queue, c"attachClient", &[ws])?;
            send_frame(
                s,
                ws,
                "aux_init",
                &[
                    ("status", call(queue, c"getStatus", &[])?),
                    ("health", spread(queue.get(c"health")?)?),
                ],
            )?;
            let history = with_default(d.get(c"viewChatHistory")?, d.get(c"loadChatHistory")?)?
                .call_plain(&[d.get(c"auxSessionId")?])?;
            send_frame(
                s,
                ws,
                "aux_history",
                &[("messages", call(history, c"slice", &[num(s, -100.)?])?)],
            )?;
            undef(s)
        }
        _ => terminal::open(s, fallback(query(url, "id")?, "".into())?),
    }
}

#[napi]
pub fn ws_router_connection(
    env: Env,
    router: Unknown<'_>,
    ws: Unknown<'_>,
    req: Unknown<'_>,
    url: Unknown<'_>,
) -> Result<sys::napi_value> {
    let s = L::new(&env, router);
    Ok(connect(s, L::new(&env, ws), L::new(&env, req), L::new(&env, url))?.raw())
}

//! Assembly for the Node compatibility server over its live process and SDK ports.
mod callbacks;
mod setup;
mod startup;
mod workflow;
use crate::{host_methods::function, js_iteration::IteratorRecord, route_response::*};
use napi_derive::napi;
use std::{cell::Cell, ffi::CStr};

fn undefined(p: L<'_>) -> Result<L<'_>> {
    p.from_value(&V::Undefined)
}

#[napi]
pub fn host_v1_error_responder(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(function(p, "v1Error", 5, 5, |p, a| {
        let target = call(a[1], c"status", &[a[2]])?;
        let send_json = target.get(c"json")?;
        let create_dto = p.get(c"createErrorDto")?;
        let context = p.get(c"requestContext")?.call_plain(&a[..2])?;
        let input = fields(p, &[])?;
        input.spread_from(context)?;
        input.define_key(text(p, "message")?, a[3])?;
        input.define_key(text(p, "code")?, a[4])?;
        send_json.call(target, &[create_dto.call_plain(&[input])?])
    })?
    .raw())
}

#[napi]
pub fn host_session_not_found(env: Env, send_error: Unknown<'_>) -> Result<sys::napi_value> {
    let send_error = L::new(&env, send_error);
    Ok(function(send_error, "v1NotFound", 2, 2, |send, args| {
        send.call_plain(&[
            args[0],
            args[1],
            num(send, 404.)?,
            text(send, "session not found")?,
            text(send, "session_not_found")?,
        ])
    })?
    .raw())
}

#[napi]
pub fn host_lan_discovery_state(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let ports = L::new(&env, ports);
    Ok(function(ports, "readState", 0, 0, |p, _| {
        let host = p.get(c"host")?;
        let port = p.get(c"getPort")?.call_plain(&[])?;
        let allow_remote = p.get(c"networkPolicy")?.get(c"allowRemote")?;
        let auth = p.get(c"authSecurity")?;
        fields(
            p,
            &[
                ("host", host),
                ("port", port),
                ("allowRemote", allow_remote),
                ("accessToken", call(auth, c"accessToken", &[])?),
                ("listening", p.get(c"server")?.get(c"listening")?),
                ("shuttingDown", call(auth, c"shuttingDown", &[])?),
            ],
        )
    })?
    .raw())
}

#[napi]
pub fn host_server_paths(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let cwd_for_session = function(p, "cwdForSession", 1, 1, |p, a| {
        let session = a[0];
        let cwd = p
            .get(c"resolveSessionCwd")?
            .call_plain(&[session, p.get(c"sessionOptions")?])?;
        if session.optional(c"type")?.is_string("gateway")? {
            p.catch(|| {
                let options = fields(p, &[("recursive", flag(p, true)?)])?;
                call(p.get(c"fs")?, c"mkdirSync", &[cwd, options])
            })?;
        }
        Ok(cwd)
    })?;
    let resolve_cwd = function(p, "resolveCwd", 2, 2, |p, a| {
        let [current, arg] = [a[0], a[1]];
        let home = || p.get(c"homeDir")?.call_plain(&[]);
        if !arg.truthy()? || arg.is_string("~")? {
            return home();
        }
        let path = p.get(c"path")?;
        if call(arg, c"startsWith", &[text(p, "~/")?])?.truthy()?
            || call(arg, c"startsWith", &[text(p, "~\\")?])?.truthy()?
        {
            return call(
                path,
                c"join",
                &[home()?, call(arg, c"slice", &[num(p, 2.)?])?],
            );
        }
        call(path, c"resolve", &[current, arg])
    })?;
    Ok(fields(
        p,
        &[
            ("cwdForSession", cwd_for_session),
            ("resolveCwd", resolve_cwd),
        ],
    )?
    .raw())
}

fn ws_frame<'a>(p: L<'a>, args: &[L<'a>]) -> Result<L<'a>> {
    let envelope = p.get(c"createWsEnvelope")?.call_plain(args)?;
    call(p.global()?.get(c"JSON")?, c"stringify", &[envelope])
}

fn broadcast<'a>(p: L<'a>, clients: L<'a>, payload: L<'a>) -> Result<L<'a>> {
    let frame = ws_frame(p, &[payload])?;
    let sockets = IteratorRecord::open(clients, c"clients is not iterable", || {
        p.global()?.get(c"Symbol")?.get(c"iterator")
    })?;
    sockets.for_each(|client| {
        if client
            .get(c"readyState")?
            .equals(p.get(c"WebSocket")?.get(c"OPEN")?)?
        {
            client.catch(|| call(client, c"send", &[frame]))?;
        }
        Ok(())
    })?;
    undefined(p)
}

#[napi]
pub fn host_server_ws(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let send_ws = function(p, "sendWs", 3, 3, |p, a| {
        let send = a[0].get(c"send")?;
        send.call(a[0], &[ws_frame(p, &a[1..])?])?;
        undefined(p)
    })?;
    let broadcast_to = function(p, "broadcastTo", 2, 2, |p, a| broadcast(p, a[0], a[1]))?;
    let terminal_broadcast = function(p, "terminalBroadcast", 2, 2, |p, a| {
        let session = call(p.get(c"sessions")?, c"get", &[a[0]])?;
        if session.truthy()? {
            broadcast(p, session.get(c"clients")?, a[1])?;
        }
        undefined(p)
    })?;
    Ok(fields(
        p,
        &[
            ("sendWs", send_ws),
            ("broadcastTo", broadcast_to),
            ("terminalBroadcast", terminal_broadcast),
        ],
    )?
    .raw())
}

#[napi]
pub fn host_control_failure_reporter(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(control_failure_reporter(L::new(&env, ports))?.raw())
}

fn control_failure_reporter(ports: L<'_>) -> Result<L<'_>> {
    function(ports, "reportHostControlFailure", 3, 3, |p, a| {
        let metrics = p.get(c"metrics")?;
        call(
            metrics,
            c"inc",
            &[text(p, "multicc_host_control_failures_total")?],
        )?;
        if a[2].is_string("compensation_failed")? {
            call(
                metrics,
                c"inc",
                &[text(p, "multicc_host_control_compensation_failures_total")?],
            )?;
        }
        let label = |value, default: &str| {
            call(
                string(fallback(value, V::from(default))?)?,
                c"slice",
                &[num(p, 0.)?, num(p, 80.)?],
            )
        };
        call(
            p.get(c"logger")?,
            c"error",
            &[
                text(p, "host_control_failure")?,
                fields(
                    p,
                    &[
                        ("component", a[0]),
                        ("stage", label(a[1], "unknown")?),
                        ("category", label(a[2], "operation_failed")?),
                    ],
                )?,
            ],
        )?;
        undefined(p)
    })
}

#[napi]
pub fn host_control_failure_ports(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let report = control_failure_reporter(L::new(&env, ports))?;
    let result = fields(report, &[])?;
    for (name, component) in [
        ("voiceSettings", "voice_settings"),
        ("tunnel", "tunnel"),
        ("hostWrite", "host_write"),
    ] {
        let callback = function(report, name, 2, 2, move |report, args| {
            report.call_plain(&[text(report, component)?, args[0], args[1]])
        })?;
        result.define_key(text(report, name)?, callback)?;
    }
    Ok(result.raw())
}

#[napi]
pub fn host_chat_message_id_factory(env: Env, now: Unknown<'_>) -> Result<sys::napi_value> {
    let now = L::new(&env, now);
    let sequence = Cell::new(0.);
    Ok(function(now, "newChatMsgId", 0, 0, move |now, _| {
        let base36 = |value| call(value, c"toString", &[num(now, 36.)?]);
        let time = base36(now.call_plain(&[])?)?;
        let index = sequence.get();
        sequence.set(index + 1.);
        let serial = base36(num(now, index)?)?;
        call(text(now, "m")?, c"concat", &[time, text(now, "-")?, serial])
    })?
    .raw())
}

#[napi]
pub fn host_watchdog_env(
    env: Env,
    environment: Unknown<'_>,
    stall_silent_default: Unknown<'_>,
) -> Result<sys::napi_value> {
    let p = L::new(&env, environment);
    let fallback = L::new(&env, stall_silent_default);
    let number = |key: &CStr, default| {
        let value = p.get(key)?;
        if value.truthy()? {
            call(p.global()?, c"Number", &[value])
        } else {
            Ok(default)
        }
    };
    let none = undefined(p)?;
    let stalled = fields(
        p,
        &[
            (
                "stallSilentMs",
                number(c"MULTICC_STALL_SILENT_MS", fallback)?,
            ),
            (
                "startingGraceMs",
                number(c"MULTICC_STALLED_STARTING_GRACE_MS", none)?,
            ),
            (
                "confirmations",
                number(c"MULTICC_STALLED_CONFIRMATIONS", none)?,
            ),
            ("cooldownMs", number(c"MULTICC_STALLED_COOLDOWN_MS", none)?),
            (
                "autoCancel",
                flag(p, p.get(c"MULTICC_STALLED_AUTO_CANCEL")?.is_string("1")?)?,
            ),
        ],
    )?;
    let provider_log = fields(
        p,
        &[
            (
                "intervalMs",
                number(c"MULTICC_PROVIDER_LOG_INTERVAL_MS", none)?,
            ),
            (
                "minSilenceMs",
                number(c"MULTICC_PROVIDER_LOG_MIN_SILENCE_MS", none)?,
            ),
        ],
    )?;
    let housekeeping = fields(
        p,
        &[
            ("retainDays", number(c"MULTICC_LOG_RETAIN_DAYS", none)?),
            (
                "keepTailBytes",
                number(c"MULTICC_LOG_KEEP_TAIL_BYTES", none)?,
            ),
        ],
    )?;
    Ok(fields(
        p,
        &[
            ("stalled", stalled),
            ("providerLog", provider_log),
            ("housekeeping", housekeeping),
        ],
    )?
    .raw())
}

pub(crate) fn probe_pid(process: L<'_>, pid: L<'_>) -> Result<bool> {
    match call(process, c"kill", &[pid, num(pid, 0.)?]) {
        Ok(_) => Ok(true),
        Err(_) => match process.exception_value()? {
            Some(error) => error.optional(c"code")?.is_string("EPERM"),
            None => Ok(false),
        },
    }
}

#[napi]
pub fn host_pid_probe(env: Env, process: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, process);
    Ok(function(p, "isPidAlive", 1, 1, |p, a| flag(p, probe_pid(p, a[0])?))?.raw())
}

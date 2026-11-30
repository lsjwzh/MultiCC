//! Ordered host closers. A runner's provider attempt and background shadows
//! are retired while its stream still exists.
use super::host::{invoke, runtime};
use super::*;

pub(super) fn http<'a>(s: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let executor = function(s, "", 2, 2, |s, a| {
        let resolve = a[0];
        let server = runtime(s, c"server")?;
        if server.truthy()? && server.get(c"listening")?.truthy()? {
            let closed = function(resolve, "", 0, 0, |resolve, _| resolve.call_plain(&[]))?;
            let installed = s.catch(|| {
                call(server, c"close", &[closed])?;
                let f = fields(s, &[("server", server), ("resolve", resolve)])?;
                let hard = function(f, "", 0, 0, |f, _| {
                    f.catch(|| call(f.get(c"server")?, c"closeAllConnections", &[]))?;
                    f.get(c"resolve")?.call_plain(&[])
                })?;
                call(
                    timer(s, c"setTimeout", &[hard, num(s, 2000.)?])?,
                    c"unref",
                    &[],
                )
            })?;
            if installed.is_some() {
                return undef(s);
            }
        }
        resolve.call_plain(&[])
    })?;
    s.global()?.get(c"Promise")?.construct(&[executor])
}
pub(super) fn bridges<'a>(s: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let work = array(s)?;
    for key in [
        c"wechatBridge",
        c"feishuBridge",
        c"telegramBridge",
        c"discordBridge",
        c"slackBridge",
    ] {
        let bridge = runtime(s, key)?;
        if callable(bridge.optional(c"stopBridge")?)? {
            call(work, c"push", &[call(bridge, c"stopBridge", &[])?])?;
        }
    }
    promise(s, c"allSettled", work)
}
pub(super) fn websockets<'a>(s: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let executor = function(s, "", 2, 2, |s, a| {
        let resolve = a[0];
        let closed = function(resolve, "", 0, 0, |resolve, _| resolve.call_plain(&[]))?;
        let installed = s.catch(|| {
            let wss = runtime(s, c"wss")?;
            wss.get(c"clients")?.for_each(|client| {
                s.catch(|| {
                    call(
                        client,
                        c"close",
                        &[num(s, 1012.)?, text(s, "server restarting")?],
                    )
                })?;
                s.catch(|| call(client, c"terminate", &[]))?;
                Ok(())
            })?;
            call(wss, c"close", &[closed])?;
            let handle = timer(s, c"setTimeout", &[resolve, num(s, 1000.)?])?;
            if handle.get(c"unref")?.truthy()? {
                call(handle, c"unref", &[])?;
            }
            undef(s)
        })?;
        if installed.is_none() {
            resolve.call_plain(&[])?;
        }
        undef(s)
    })?;
    s.global()?.get(c"Promise")?.construct(&[executor])
}
fn stop_aux(s: L<'_>) -> Result<()> {
    let aux = runtime(s, c"auxQueue")?;
    let err = error_value(s, "server is shutting down")?;
    err.set(c"code", text(s, "SERVER_SHUTTING_DOWN")?)?;
    call(aux.get(c"queue")?, c"splice", &[num(s, 0.)?])?.for_each(|job| {
        job.assign(c"cancelled", flag(s, true)?)?;
        s.catch(|| call(job, c"reject", &[err]))?;
        Ok(())
    })?;
    let running = aux.get(c"running")?;
    if running.truthy()? {
        running.for_each(|job| job.assign(c"cancelled", flag(s, true)?))?;
    }
    let current = aux.get(c"currentTask")?;
    if current.truthy()? {
        current.assign(c"cancelled", flag(s, true)?)?;
    }
    Ok(())
}
pub(super) fn sessions<'a>(s: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    stop_aux(s)?;
    call(runtime(s, c"turnProgressHeartbeat")?, c"stopAll", &[])?;
    let background = runtime(s, c"backgroundTaskRuntime")?;
    runtime(s, c"chatSessions")?.for_each(|entry| {
        let (name, cs) = entry.iterator_pair()?;
        s.catch(|| invoke(s, c"cancelClassify", &[cs]))?;
        let runner = cs.optional(c"_activeRunner")?;
        if cs.truthy()? {
            invoke(s, c"assignKillReason", &[runner, text(s, "shutdown")?])?;
        }
        let attempt = runner.optional(c"providerAttempt")?;
        if attempt.truthy()? {
            let facts = fields(
                s,
                &[
                    ("outcome", text(s, "failed")?),
                    ("errorCategory", text(s, "cancelled")?),
                    ("reasonCode", text(s, "shutdown")?),
                ],
            )?;
            s.catch(|| invoke(s, c"finishProviderAttempt", &[attempt, facts]))?;
        }
        s.catch(|| {
            call(
                background,
                c"reapSessionShadows",
                &[name, fields(s, &[("reason", text(s, "shutdown")?)])?],
            )
        })?;
        s.catch(|| call(runtime(s, c"chatStream")?, c"close", &[name]))?;
        let proc = cs.optional(c"claudeProc")?;
        if proc.truthy()? {
            s.catch(|| call(proc, c"kill", &[text(s, "SIGTERM")?]))?;
            cs.assign(c"claudeProc", null(s)?)?;
        }
        if cs.optional(c"clients")?.truthy()? {
            call(runtime(s, c"replay")?, c"clearClients", &[name])?;
        }
        Ok(())
    })?;
    call(background, c"stopAll", &[])?;
    let sessions = runtime(s, c"sessions")?;
    let captures = array(s)?;
    sessions.for_each(|entry| {
        let (id, session) = entry.iterator_pair()?;
        call(sessions, c"delete", &[id])?;
        for (key, clear) in [
            (c"captureTimer", c"clearInterval"),
            (c"exitCheckTimer", c"clearInterval"),
            (c"_statusIdleTimer", c"clearTimeout"),
        ] {
            let t = session.get(key)?;
            if t.truthy()? {
                timer(s, clear, &[t])?;
            }
        }
        s.catch(|| invoke(s, c"cleanupPushMonitor", &[id]))?;
        let capture = invoke(s, c"stopOutputCapture", &[session])?;
        call(captures, c"push", &[recover(capture, s, noop)?])?;
        Ok(())
    })?;
    then(promise(s, c"allSettled", captures)?, s, noop)
}
pub(super) fn orchestration<'a>(s: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    call(runtime(s, c"routerToolHost")?, c"clear", &[])?;
    let orch = invoke(s, c"getOrchestrationRuntime", &[])?;
    if !orch.truthy()? {
        return undef(s);
    }
    let method = if callable(orch.get(c"dispose")?)? {
        c"dispose"
    } else {
        c"stop"
    };
    call(orch, method, &[])
}

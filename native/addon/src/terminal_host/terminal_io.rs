use super::*;

pub(super) fn poll_session_id(p: L<'_>) -> Result<()> {
    let root = p.get(c"spawn")?.get(c"codexHome")?;
    let root = if root.truthy()? {
        call(
            ports(p)?.get(c"path")?,
            c"join",
            &[root, text(p, "sessions")?],
        )?
    } else {
        root
    };
    p.set(c"captureRoot", root)?;
    let timer = port(
        p,
        c"pollCodexSessionId",
        &[
            function(p, "findSessionId", 0, 0, |p, _| {
                call(
                    ports(p)?.get(c"sessionPolicy")?,
                    c"findCodexSessionId",
                    &[
                        p.get(c"cwd")?,
                        num(p, p.get(c"launchTime")?.number()? - 2000.)?,
                        p.get(c"captureRoot")?,
                    ],
                )
            })?,
            function(p, "captureCurrent", 0, 0, |p, _| {
                let record = p.get(c"record")?;
                let session = p.get(c"session")?;
                flag(
                    p,
                    session
                        .get(c"captureTimer")?
                        .equals(p.get(c"captureTimer")?)?
                        && current(p)?
                        && call(ports(p)?.get(c"persistedSessions")?, c"get", &[id(p)?])?
                            .equals(record)?
                        && !record.get(c"cliSessionId")?.truthy()?,
                )
            })?,
            function(p, "captureFinished", 2, 2, |p, a| {
                let session = p.get(c"session")?;
                session.assign(c"captureTimer", null(p)?)?;
                let label = fold_string(id(p)?)?;
                if a[0].truthy()? {
                    p.get(c"record")?.assign(c"cliSessionId", a[0])?;
                    session.assign(c"cliSessionId", a[0])?;
                    port(
                        p,
                        c"saveSessions",
                        &[text(p, "timer.codex-session-id-capture")?],
                    )?;
                    log(
                        p,
                        c"log",
                        &format!(
                            "[multicc] Captured codex session id for {label}: {}",
                            fold_string(a[0])?
                        ),
                    )?;
                } else {
                    let message =
                        fallback(a[1].optional(c"message")?, V::from("no match after 30s"))?;
                    log(
                        p,
                        c"warn",
                        &format!(
                            "[multicc] Failed to capture codex session id for {label}: {}",
                            fold_string(message)?
                        ),
                    )?;
                }
                undef(p)
            })?,
        ],
    )?;
    p.set(c"captureTimer", timer)?;
    p.get(c"session")?.assign(c"captureTimer", timer)
}

fn status<'a>(p: L<'a>, value: &str) -> Result<L<'a>> {
    port(
        p,
        c"setSessionStatus",
        &[id(p)?, fields(p, &[("status", text(p, value)?)])?],
    )
}

fn active_output(p: L<'_>) -> Result<()> {
    let session = p.get(c"session")?;
    let statuses = port(p, c"getWorkspaceStatus", &[])?;
    if !call(statuses, c"get", &[id(p)?])?
        .optional(c"status")?
        .is_string("running")?
    {
        status(p, "running")?;
    }
    let idle = session.get(c"_statusIdleTimer")?;
    if idle.truthy()? {
        port(p, c"clearTimeout", &[idle])?;
    }
    let timer = port(
        p,
        c"setTimeout",
        &[
            function(p, "markIdle", 0, 0, |p, _| {
                status(p, "idle")?;
                undef(p)
            })?,
            num(p, 2000.)?,
        ],
    )?;
    session.assign(c"_statusIdleTimer", timer)
}

pub(super) fn wire_stream<'a>(p: L<'a>, stream: L<'a>, track_activity: bool) -> Result<()> {
    let decoder = ports(p)?
        .get(c"StringDecoder")?
        .construct(&[text(p, "utf8")?])?;
    let io = fields(p, &[("capture", p), ("decoder", decoder)])?;
    let on_data = function(io, "terminalOutput", 1, 1, move |io, a| {
        let data = call(io.get(c"decoder")?, c"write", &[a[0]])?;
        if !data.truthy()? {
            return undef(io);
        }
        let p = io.get(c"capture")?;
        let session = p.get(c"session")?;
        session.assign(c"lastActivity", date(p, &[])?)?;
        let output = fields(p, &[("type", text(p, "output")?), ("data", data)])?;
        port(p, c"broadcastTo", &[session.get(c"clients")?, output])?;
        port(p, c"pushOnOutput", &[id(p)?, data])?;
        if track_activity {
            active_output(p)?;
        }
        undef(p)
    })?;
    call(stream, c"on", &[text(p, "data")?, on_data])?;
    let mut on_end = p.get(c"streamEnd")?;
    if on_end.undefined()? {
        on_end = function(p, "terminalStreamEnd", 1, 1, schedule_stream_check)?;
        p.set(c"streamEnd", on_end)?;
    }
    call(stream, c"on", &[text(p, "end")?, on_end])?;
    call(stream, c"on", &[text(p, "error")?, on_end])?;
    Ok(())
}

fn schedule_stream_check<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    if current(p)? {
        let handler = function(p, "checkStreamAfterExit", 0, 0, |p, _| {
            async_result(p, || {
                if current(p)? {
                    then(port(p, c"tmuxHasSession", &[id(p)?])?, p, stream_checked)
                } else {
                    undef(p)
                }
            })
        })?;
        port(p, c"setTimeout", &[handler, num(p, 500.)?])?;
    }
    undef(p)
}

fn stream_checked<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let label = fold_string(id(p)?)?;
    let session = p.get(c"session")?;
    if a[0].truthy()? {
        log(
            p,
            c"log",
            &format!("[multicc] Stream died for {label}, restarting output capture..."),
        )?;
        return then(port(p, c"stopOutputCapture", &[session])?, p, reopen_stream);
    }
    log(
        p,
        c"log",
        &format!("[multicc] Session {label} exited (tmux session gone)"),
    )?;
    port(p, c"cleanupPushMonitor", &[id(p)?])?;
    let timer = session.get(c"captureTimer")?;
    if timer.truthy()? {
        port(p, c"clearInterval", &[timer])?;
        session.assign(c"captureTimer", null(p)?)?;
    }
    let cli = port(
        p,
        c"displayNameOf",
        &[fallback(session.get(c"cli")?, V::from("claude"))?],
    )?;
    let exit = format!(
        "\r\n\x1b[33m[{} process exited]\x1b[0m\r\n",
        fold_string(cli)?
    );
    let output = fields(p, &[("type", text(p, "exit")?), ("data", text(p, &exit)?)])?;
    port(p, c"broadcastTo", &[session.get(c"clients")?, output])?;
    then(port(p, c"stopOutputCapture", &[session])?, p, remove_exited)
}

fn reopen_stream<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let reopened = async_result(p, || {
        then(port(p, c"startOutputCapture", &[id(p)?])?, p, |p, a| {
            let stream = a[0].get(c"stream")?;
            let session = p.get(c"session")?;
            session.assign(c"outputStream", stream)?;
            session.assign(c"fifoPath", a[0].get(c"fifoPath")?)?;
            wire_stream(p, stream, false)?;
            undef(p)
        })
    })?;
    recover(reopened, p, |p, a| {
        let message = format!(
            "[multicc] Failed to restart output capture for {}:",
            fold_string(id(p)?)?
        );
        call(
            ports(p)?.get(c"logger")?,
            c"error",
            &[text(p, &message)?, a[0].get(c"message")?],
        )?;
        undef(p)
    })
}

fn remove_exited<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let record = p.get(c"record")?;
    call(ports(p)?.get(c"sessions")?, c"delete", &[id(p)?])?;
    if record.get(c"loginFlow")?.truthy()? {
        call(ports(p)?.get(c"persistedSessions")?, c"delete", &[id(p)?])?;
        port(
            p,
            c"saveSessions",
            &[text(p, "runtime.login-terminal-exit")?],
        )?;
        let frame = fields(
            p,
            &[("type", text(p, "session_deleted")?), ("sessionId", id(p)?)],
        )?;
        port(p, c"workspaceBroadcast", &[record.get(c"dirId")?, frame])?;
    }
    undef(p)
}

pub(super) fn track_exit(p: L<'_>) -> Result<()> {
    let handler = function(p, "probeTerminalExit", 0, 0, |p, _| {
        async_result(p, || {
            if !current(p)? {
                port(
                    p,
                    c"clearInterval",
                    &[p.get(c"session")?.get(c"exitCheckTimer")?],
                )?;
                return undef(p);
            }
            then(port(p, c"tmuxHasSession", &[id(p)?])?, p, |p, a| {
                if !a[0].truthy()? {
                    port(
                        p,
                        c"clearInterval",
                        &[p.get(c"session")?.get(c"exitCheckTimer")?],
                    )?;
                    schedule_stream_check(p, &mut [])?;
                }
                undef(p)
            })
        })
    })?;
    let timer = port(p, c"setInterval", &[handler, num(p, 3000.)?])?;
    p.get(c"session")?.assign(c"exitCheckTimer", timer)
}

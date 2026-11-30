use super::*;
use multicc_core::js::JsString;

fn console<'a>(s: L<'a>, method: &CStr, message: &str) -> Result<L<'a>> {
    call(s.global()?.get(c"console")?, method, &[text(s, message)?])
}
fn refuse(s: L<'_>, message: L<'_>) -> Result<()> {
    let ws = s.get(c"ws")?;
    send_frame(s, ws, "error", &[("data", message)])?;
    call(ws, c"close", &[])?;
    Ok(())
}
fn failed_launch<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let cli = fallback(s.get(c"persisted")?.get(c"cli")?, "claude".into())?;
    let e = a[0];
    let code = e.get(c"code")?;
    let failure = call(
        s.get(c"native")?,
        c"wsTerminalLaunchFailure",
        &[
            cli,
            flag(s, code.is_string("ENOENT")?)?,
            string(fallback(e.get(c"path")?, "".into())?)?,
            string(e.get(c"message")?)?,
        ],
    )?;
    let details = fields(
        s,
        &[
            ("sessionId", s.get(c"sessionId")?),
            ("cli", cli),
            ("code", fallback(code, V::Null)?),
            (
                "dependency",
                fallback(failure.get(c"dependency")?, V::Null)?,
            ),
        ],
    )?;
    call(
        s.get(c"deps")?.get(c"logger")?,
        c"warn",
        &[text(s, "terminal_launch_failed")?, details],
    )?;
    refuse(s, failure.get(c"message")?)?;
    undef(s)
}
pub(super) fn open<'a>(s: L<'a>, id: L<'a>) -> Result<L<'a>> {
    s.set(c"sessionId", id)?;
    let d = s.get(c"deps")?;
    let sessions = d.get(c"sessions")?;
    let label = fold_string(id)?;
    if id.truthy()? && call(sessions, c"has", &[id])?.truthy()? {
        let session = call(sessions, c"get", &[id])?;
        let count = session.get(c"clients")?.get(c"size")?.number()? + 1.;
        console(
            s,
            c"log",
            &format!("[multicc] Client attached to session {label} ({count} total)"),
        )?;
        return attach(s, session);
    }
    let persisted = call(d.get(c"persistedSessions")?, c"get", &[id])?;
    if !persisted.truthy()? {
        refuse(s, text(s, &format!("Session {label} does not exist.\r\nCreate one in the dashboard first (Manage → pick a directory → + Terminal).\r\n"))?)?;
        return undef(s);
    }
    let kind = persisted.get(c"kind")?;
    if kind.truthy()? && !kind.is_string("terminal")? {
        refuse(
            s,
            text(
                s,
                &format!(
                    "Session {label} is a {} session, not a terminal.\r\n",
                    fold_string(kind)?
                ),
            )?,
        )?;
        return undef(s);
    }
    console(
        s,
        c"log",
        &format!("[multicc] Spawning terminal session {label}"),
    )?;
    s.set(c"persisted", persisted)?;
    // The rejection handler covers creation only, just as the original await did.
    let run = async_result(s, || dep(s, c"createSession", &[id]))?;
    call(
        run,
        c"then",
        &[
            function(s, "attach", 1, 1, |s, a| attach(s, a[0]))?,
            function(s, "launchFailure", 1, 1, failed_launch)?,
        ],
    )
}

fn detach(s: L<'_>) -> Result<()> {
    let ws = s.get(c"ws")?;
    let session = s.get(c"session")?;
    call(session.get(c"clients")?, c"delete", &[ws])?;
    if session.get(c"primaryClient")?.equals(ws)? {
        session.assign(c"primaryClient", null(s)?)?;
    }
    dep(s, c"applyMaxClientSize", &[session])?;
    Ok(())
}
fn finish_attach<'a>(s: L<'a>, snapshot: L<'a>) -> Result<L<'a>> {
    let ws = s.get(c"ws")?;
    if !ws.get(c"readyState")?.is_number(1.)? {
        return undef(s);
    }
    if snapshot.truthy()? && call(snapshot, c"trim", &[])?.truthy()? {
        send_frame(s, ws, "snapshot", &[("data", snapshot)])?;
    }
    call(s.get(c"session")?.get(c"clients")?, c"add", &[ws])?;
    s.set(c"attached", flag(s, true)?)?;
    let held = s.get(c"held")?;
    s.set(c"held", undef(s)?)?;
    held.for_each(|raw| receive(s, raw))?;
    undef(s)
}
fn attach<'a>(s: L<'a>, session: L<'a>) -> Result<L<'a>> {
    let ws = s.get(c"ws")?;
    let id = s.get(c"sessionId")?;
    send_frame(
        s,
        ws,
        "session_id",
        &[
            ("id", id),
            ("cli", fallback(session.get(c"cli")?, "claude".into())?),
        ],
    )?;
    s.set(c"session", session)?;
    s.set(c"input", text(s, "")?)?;
    s.set(c"firstResize", flag(s, true)?)?;
    s.set(c"attached", flag(s, false)?)?;
    s.set(c"held", array(s)?)?;
    set_listener(
        ws,
        "message",
        function(s, "message", 1, 1, |s, a| {
            if s.get(c"attached")?.is_true()? {
                receive(s, a[0])?;
            } else {
                call(s.get(c"held")?, c"push", &[a[0]])?;
            }
            undef(s)
        })?,
        false,
    )?;
    set_listener(
        ws,
        "close",
        function(s, "detach", 0, 0, |s, _| {
            detach(s)?;
            console(
                s,
                c"log",
                &format!(
                    "[multicc] Client left session {} ({} remaining)",
                    fold_string(s.get(c"sessionId")?)?,
                    fold_string(s.get(c"session")?.get(c"clients")?.get(c"size")?)?
                ),
            )
        })?,
        false,
    )?;
    set_listener(
        ws,
        "error",
        function(s, "socketError", 1, 1, |s, a| {
            call(
                s.global()?.get(c"console")?,
                c"error",
                &[
                    text(s, "[multicc] WebSocket error:")?,
                    a[0].get(c"message")?,
                ],
            )?;
            detach(s)?;
            undef(s)
        })?,
        false,
    )?;
    let capture = s.get(c"deps")?.get(c"tmuxCaptureSnapshot")?;
    if !callable(capture)? {
        return finish_attach(s, undef(s)?);
    }
    let snapshot = async_result(s, || capture.call_plain(&[id]))?;
    call(
        snapshot,
        c"then",
        &[
            function(s, "snapshot", 1, 1, |s, a| finish_attach(s, a[0]))?,
            function(s, "noSnapshot", 0, 0, |s, _| finish_attach(s, undef(s)?))?,
        ],
    )
}

fn receive(s: L<'_>, raw: L<'_>) -> Result<()> {
    let result = (|| -> Result<()> {
        let msg = json_call(s, c"parse", call(raw, c"toString", &[])?)?;
        let session = s.get(c"session")?;
        match msg
            .get(c"type")?
            .string()?
            .map(|v| v.to_string_lossy())
            .as_deref()
        {
            Some("input") => input(s, session, msg.get(c"data")?),
            Some("resize") => resize(s, session, msg),
            Some("upload") => upload(s, msg),
            _ => Ok(()),
        }
    })();
    if let Err(err) = result {
        let e = match s.exception_value()? {
            Some(v) => v,
            None => error_value(s, &err.reason)?,
        };
        call(
            s.global()?.get(c"console")?,
            c"error",
            &[
                text(s, "[multicc] Bad message:")?,
                e.get(c"message")?,
                e.get(c"stack")?,
            ],
        )?;
    }
    Ok(())
}
fn input(s: L<'_>, session: L<'_>, data: L<'_>) -> Result<()> {
    let mut buffer = s.get(c"input")?.coerce_string()?.into_units();
    let read = |s: L<'_>, units: &mut Vec<u16>| -> Result<()> {
        let line = s.from_value(&V::String(JsString::from_units(std::mem::take(units))))?;
        let arg = cd_argument(s, line)?;
        if !arg.undefined()? {
            let next = dep(s, c"resolveCwd", &[session.get(c"cwd")?, arg])?;
            session.assign(c"cwd", next)?;
            console(
                s,
                c"log",
                &format!(
                    "[multicc] Session {} cwd → {}",
                    fold_string(session.get(c"id")?)?,
                    fold_string(next)?
                ),
            )?;
        }
        Ok(())
    };
    if let Some(chars) = data.string()? {
        for unit in chars.as_units() {
            match unit {
                13 | 10 => read(s, &mut buffer)?,
                3 | 21 => buffer.clear(),
                127 | 8 => {
                    buffer.pop();
                }
                ch if *ch >= 32 => buffer.push(*ch),
                _ => {}
            }
        }
    } else {
        // Preserve the iterator semantics for JSON arrays as well as strings.
        data.for_each(|ch| {
            if ch.is_string("\r")? || ch.is_string("\n")? {
                read(s, &mut buffer)?;
            } else if ch.is_string("\x03")? || ch.is_string("\x15")? {
                buffer.clear();
            } else if ch.is_string("\x7f")? || ch.is_string("\x08")? {
                buffer.pop();
            } else if let Some(ch) = ch.string()? {
                if ch.as_units() >= &[32u16][..] {
                    buffer.extend_from_slice(ch.as_units());
                }
            } else if ch.number()? >= 0. {
                buffer.extend(ch.coerce_string()?.into_units());
            }
            Ok(())
        })?;
    }
    s.set(
        c"input",
        s.from_value(&V::String(JsString::from_units(buffer)))?,
    )?;
    session.assign(c"primaryClient", s.get(c"ws")?)?;
    dep(s, c"tmuxWriteInput", &[session.get(c"id")?, data])?;
    session.assign(c"lastActivity", s.global()?.get(c"Date")?.construct(&[])?)?;
    if call(data, c"includes", &[text(s, "\r")?])?.truthy()?
        || call(data, c"includes", &[text(s, "\n")?])?.truthy()?
    {
        dep(s, c"pushOnInput", &[session.get(c"id")?])?;
    }
    Ok(())
}
fn cd_argument<'a>(s: L<'a>, line: L<'a>) -> Result<L<'a>> {
    // Keep the terminal's JS whitespace, UTF-16 and escape-sequence rules.
    let regexp = s.global()?.get(c"RegExp")?;
    let ansi = regexp.construct(&[text(s, r"\x1b(?:\[[0-9;?]*[A-Za-z~]|.)")?, text(s, "g")?])?;
    let clean = call(call(line, c"trim", &[])?, c"replace", &[ansi, text(s, "")?])?;
    let cd = regexp.construct(&[text(s, r"^cd(?:\s+(.+))?$")?])?;
    let matched = call(cd, c"exec", &[clean])?;
    if matched.nullish()? {
        return undef(s);
    }
    let target = call(fallback(matched.element(1)?, "".into())?, c"trim", &[])?;
    let quotes = regexp.construct(&[text(s, r#"^["']|["']$"#)?, text(s, "g")?])?;
    call(target, c"replace", &[quotes, text(s, "")?])
}
fn resize(s: L<'_>, session: L<'_>, msg: L<'_>) -> Result<()> {
    let ws = s.get(c"ws")?;
    let math = s.global()?.get(c"Math")?;
    let cols = call(math, c"max", &[num(s, 1.)?, msg.get(c"cols")?])?;
    let rows = call(math, c"max", &[num(s, 1.)?, msg.get(c"rows")?])?;
    ws.assign(c"_desiredCols", cols)?;
    ws.assign(c"_desiredRows", rows)?;
    if s.get(c"firstResize")?.is_true()? && session.get(c"clients")?.get(c"size")?.number()? <= 1. {
        s.set(c"firstResize", flag(s, false)?)?;
        let wider = num(s, cols.number()? + 1.)?;
        dep(s, c"tmuxResize", &[session.get(c"id")?, wider, rows])?;
        session.assign(c"appliedCols", wider)?;
        session.assign(c"appliedRows", rows)?;
    }
    dep(s, c"applyMaxClientSize", &[session])?;
    Ok(())
}
fn upload(s: L<'_>, msg: L<'_>) -> Result<()> {
    let d = s.get(c"deps")?;
    let path = d.get(c"path")?;
    let name = msg.get(c"name")?;
    let clean = |value: String, limit: usize| {
        value
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(limit)
            .collect::<String>()
    };
    let mut ext = if name.truthy()? {
        clean(fold_string(call(path, c"extname", &[name])?)?, 10)
    } else {
        String::new()
    };
    if ext.is_empty() {
        let parts = call(msg.get(c"mime")?, c"split", &[text(s, "/")?])?;
        ext = clean(fold_string(fallback(parts.element(1)?, "bin".into())?)?, 8);
    }
    let basename = format!("multicc_{}.{}", fold_string(port(s, c"now", &[])?)?, ext);
    let temp = call(
        path,
        c"join",
        &[call(d.get(c"os")?, c"tmpdir", &[])?, text(s, &basename)?],
    )?;
    let bytes = call(
        s.global()?.get(c"Buffer")?,
        c"from",
        &[msg.get(c"data")?, text(s, "base64")?],
    )?;
    call(
        d.get(c"fs")?,
        c"writeFileSync",
        &[temp, bytes, fields(s, &[("mode", num(s, 0o600 as f64)?)])?],
    )?;
    console(
        s,
        c"log",
        &format!("[multicc] Saved upload: {}", fold_string(temp)?),
    )?;
    send_frame(
        s,
        s.get(c"ws")?,
        "file_saved",
        &[
            ("tempId", msg.get(c"tempId")?),
            ("path", temp),
            ("name", name),
        ],
    )?;
    Ok(())
}

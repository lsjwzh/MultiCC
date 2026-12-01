use super::*;
pub(super) fn annotate<'a>(s: L<'a>, proc: L<'a>, token: L<'a>) -> Result<()> {
    if token.truthy()? && proc.get(c"pid")?.truthy()? {
        let f = fields(s, &[("state", s), ("proc", proc), ("token", token)])?;
        call(
            s.global()?,
            c"setImmediate",
            &[function(f, "annotateWriter", 0, 0, |f, _| {
                safe(
                    f.get(c"state")?,
                    c"annotateWriter",
                    &[f.get(c"token")?, f.get(c"proc")?.get(c"pid")?],
                )?;
                undef(f)
            })?],
        )?;
    }
    Ok(())
}
pub(super) fn escalate(proc: L<'_>, grace: f64) -> Result<()> {
    let killer = timer(
        proc,
        function(proc, "kill", 0, 0, |proc, _| {
            proc.catch(|| call(proc, c"kill", &[text(proc, "SIGKILL")?]))?;
            undef(proc)
        })?,
        num(proc, grace)?,
    )?;
    proc.catch(|| {
        call(
            proc,
            c"once",
            &[
                text(proc, "exit")?,
                function(killer, "exited", 0, 0, |t, _| {
                    call(t.global()?, c"clearTimeout", &[t])?;
                    undef(t)
                })?,
            ],
        )
    })?;
    Ok(())
}
fn matches(f: L<'_>) -> Result<bool> {
    let s = f.get(c"state")?;
    Ok(current(s)? && s.get(c"proc")?.equals(f.get(c"proc")?)?)
}
pub(super) fn spawn(s: L<'_>) -> Result<L<'_>> {
    let identity = fields(s, &[("sessionId", s.get(c"threadId")?)])?;
    trigger(s, c"beforeSpawn", &[identity])?;
    let writer = if callable(s.get(c"acquireWriter")?)? {
        call(s, c"acquireWriter", &[identity])?
    } else {
        null(s)?
    };
    let args = protocol::args(s)?;
    let env = s.get(c"env")?;
    let env = if env.truthy()?
        && call(s.global()?.get(c"Object")?, c"keys", &[env])?
            .get(c"length")?
            .truthy()?
    {
        env
    } else {
        let out = spread(s.get(c"ports")?.get(c"process")?.get(c"env")?)?;
        out.set(c"TERM", text(s, "dumb")?)?;
        out.set(c"NO_COLOR", text(s, "1")?)?;
        out
    };
    let opts = fields(
        s,
        &[
            ("windowsHide", flag(s, true)?),
            ("cwd", s.get(c"cwd")?),
            ("env", env),
        ],
    )?;
    opts.spread_from(call(
        s.get(c"ports")?.get(c"writerGroup")?,
        c"detachedSpawn",
        &[],
    )?)?;
    opts.set(
        c"stdio",
        list(s, &[text(s, "pipe")?, text(s, "pipe")?, text(s, "pipe")?])?,
    )?;
    let proc = match port(s, c"spawn", &[s.get(c"cmd")?, args, opts]) {
        Ok(p) => p,
        Err(e) => {
            let ex = s.exception_value()?;
            if writer.truthy()? {
                safe(s, c"releaseWriter", &[writer])?;
            }
            return Err(if let Some(ex) = ex {
                ex.throw_error()
            } else {
                e
            });
        }
    };
    s.set(c"proc", proc)?;
    set(s, c"recycleRequested", false)?;
    proc.set(c"writerLeaseToken", fallback(writer, V::Null)?)?;
    annotate(s, proc, writer)?;
    trigger(s, c"onSpawn", &[proc])?;
    let f = fields(s, &[("state", s), ("proc", proc)])?;
    call(
        proc,
        c"once",
        &[
            text(s, "close")?,
            function(f, "releaseGroup", 0, 0, |f, _| {
                let s = f.get(c"state")?;
                let proc = f.get(c"proc")?;
                let token = proc.get(c"writerLeaseToken")?;
                proc.set(c"writerLeaseToken", null(s)?)?;
                if !token.truthy()? {
                    return undef(s);
                }
                let release = fields(s, &[("state", s), ("token", token)])?;
                call(
                    s.get(c"ports")?.get(c"writerGroup")?,
                    c"whenGroupEmpty",
                    &[
                        proc.get(c"pid")?,
                        function(release, "releaseWriter", 0, 0, |f, _| {
                            safe(f.get(c"state")?, c"releaseWriter", &[f.get(c"token")?])?;
                            undef(f)
                        })?,
                    ],
                )?;
                undef(s)
            })?,
        ],
    )?;
    let retain = if s.get(c"protocol")?.is_string("agy")? {
        protocol::extra(s, c"retainsHome")?.truthy()?
    } else {
        s.get(c"protocol")?.is_string("codex")?
    };
    if retain {
        call(
            proc,
            c"once",
            &[
                text(s, "close")?,
                port(
                    s,
                    c"retainResidentRoute",
                    &[s.get(c"env")?.optional(c"CODEX_HOME")?],
                )?,
            ],
        )?;
    }
    s.set(c"spawnedFingerprint", protocol::fingerprint(s)?)?;
    s.set(c"spawnedVault", port(s, c"envDigest", &[s.get(c"env")?])?)?;
    s.set(c"backgroundActive", num(s, 0.)?)?;
    s.set(c"nativeTaskIds", s.global()?.get(c"Set")?.construct(&[])?)?;
    s.set(c"lineBuf", text(s, "")?)?;
    s.set(c"stderrTail", text(s, "")?)?;
    s.set(c"jsonlParseErrors", num(s, 0.)?)?;
    call(
        proc.get(c"stdout")?,
        c"on",
        &[
            text(s, "data")?,
            function(f, "stdout", 1, 1, |f, a| {
                if matches(f)? {
                    stdout(f.get(c"state")?, a[0])?;
                }
                undef(f)
            })?,
        ],
    )?;
    call(
        proc.get(c"stderr")?,
        c"on",
        &[
            text(s, "data")?,
            function(f, "stderr", 1, 1, |f, a| {
                if matches(f)? {
                    let s = f.get(c"state")?;
                    let all = text(
                        s,
                        &format!(
                            "{}{}",
                            fold_string(s.get(c"stderrTail")?)?,
                            fold_string(call(a[0], c"toString", &[])?)?
                        ),
                    )?;
                    s.set(c"stderrTail", call(all, c"slice", &[num(s, -1000.)?])?)?;
                }
                undef(f)
            })?,
        ],
    )?;
    call(
        proc.get(c"stdin")?,
        c"on",
        &[
            text(s, "error")?,
            function(f, "stdinError", 0, 0, |f, _| {
                if matches(f)? {
                    let s = f.get(c"state")?;
                    set(s, c"recycling", true)?;
                    let proc = f.get(c"proc")?;
                    s.catch(|| call(proc, c"kill", &[text(s, "SIGTERM")?]))?;
                    escalate(proc, 1500.)?;
                }
                undef(f)
            })?,
        ],
    )?;
    call(
        proc,
        c"on",
        &[
            fallback(protocol::extra(s, c"exitEvent")?, "exit".into())?,
            function(f, "exit", 2, 2, |f, a| {
                if matches(f)? {
                    exit(f.get(c"state")?, a[0], a[1], undef(f)?)?;
                }
                undef(f)
            })?,
        ],
    )?;
    call(
        proc,
        c"on",
        &[
            text(s, "error")?,
            function(f, "processError", 1, 1, |f, a| {
                if matches(f)? {
                    let s = f.get(c"state")?;
                    if !f.get(c"proc")?.get(c"pid")?.truthy()? {
                        exit(s, null(s)?, null(s)?, a[0])?;
                    } else {
                        set(s, c"recycling", true)?;
                    }
                }
                undef(f)
            })?,
        ],
    )?;
    Ok(proc)
}
fn exit<'a>(s: L<'a>, code: L<'a>, signal: L<'a>, err: L<'a>) -> Result<()> {
    clear_idle(s)?;
    let was = s.get(c"busy")?;
    let cur = s.get(c"current")?;
    for k in [c"proc", c"current", c"spawnedFingerprint", c"spawnedVault"] {
        s.set(k, null(s)?)?;
    }
    set(s, c"busy", false)?;
    set(s, c"recycling", false)?;
    s.set(c"backgroundActive", num(s, 0.)?)?;
    trigger(s.get(c"nativeTaskIds")?, c"clear", &[])?;
    if was.truthy()? && cur.truthy()? && callable(cur.get(c"reject")?)? {
        let msg = if err.truthy()? {
            err.get(c"message")?
        } else {
            let tail = call(
                fallback(s.get(c"stderrTail")?, "".into())?,
                c"slice",
                &[num(s, -200.)?],
            )?;
            text(
                s,
                &format!(
                    "app-server exited code={}{}: {}",
                    fold_string(code)?,
                    if signal.truthy()? {
                        format!("/{}", fold_string(signal)?)
                    } else {
                        String::new()
                    },
                    fold_string(tail)?
                ),
            )?
        };
        call(
            cur,
            c"reject",
            &[s.global()?.get(c"Error")?.construct(&[msg])?],
        )?;
    }
    safe(
        s,
        c"onExit",
        &[fields(
            s,
            &[
                ("code", code),
                ("signal", signal),
                ("err", fallback(err, V::Null)?),
                ("wasBusy", was),
            ],
        )?],
    )?;
    pump(s)
}
fn background<'a>(s: L<'a>, active: L<'a>) -> Result<()> {
    let was = s.get(c"backgroundActive")?;
    s.set(c"backgroundActive", active)?;
    if prop(s, c"busy")? || prop(s, c"recycling")? || !alive(s)? {
        return Ok(());
    }
    if active.number()? > 0. {
        return clear_idle(s);
    }
    if !was.truthy()? {
        return Ok(());
    }
    if prop(s, c"recycleRequested")? && !queued(s)? {
        set(s, c"recycleRequested", false)?;
        return recycle_child(s);
    }
    arm_idle(s)
}
fn finish<'a>(s: L<'a>, event: L<'a>) -> Result<()> {
    set(s, c"started", true)?;
    let cur = s.get(c"current")?;
    s.set(c"current", null(s)?)?;
    set(s, c"busy", false)?;
    if cur.truthy()? && callable(cur.get(c"resolve")?)? {
        call(cur, c"resolve", &[fields(s, &[("result", event)])?])?;
    }
    arm_idle(s)?;
    pump(s)
}
fn stdout<'a>(s: L<'a>, chunk: L<'a>) -> Result<()> {
    let cur = s.get(c"current")?;
    if cur.truthy()? && !prop(cur, c"firstByteReported")? && callable(cur.get(c"onTiming")?)? {
        set(cur, c"firstByteReported", true)?;
        safe(cur, c"onTiming", &[text(s, "firstByte")?])?;
    }
    let mut buffer = fold_string(s.get(c"lineBuf")?)?;
    buffer.push_str(&fold_string(call(chunk, c"toString", &[])?)?);
    s.set(c"lineBuf", text(s, &buffer)?)?;
    loop {
        let buffer = fold_string(s.get(c"lineBuf")?)?;
        let Some(i) = buffer.find('\n') else {
            break;
        };
        let line = &buffer[..i];
        s.set(c"lineBuf", text(s, &buffer[i + 1..])?)?;
        if line.trim().is_empty() {
            continue;
        }
        let event = match s.catch(|| json_call(s, c"parse", text(s, line)?))? {
            Some(v) => v,
            None => {
                let count = s.get(c"jsonlParseErrors")?.number()? + 1.;
                s.set(c"jsonlParseErrors", num(s, count)?)?;
                if count <= 5. {
                    call(s.global()?.get(c"console")?,c"warn",&[text(s,&format!("[multicc/codex-app-stream] [{}] malformed JSON line dropped (#{count}, {} bytes)",fold_string(s.get(c"name")?)?,line.encode_utf16().count()))?])?;
                }
                continue;
            }
        };
        let read = protocol::read(s, event)?;
        if !read.truthy()? {
            continue;
        }
        if event
            .optional(c"method")?
            .is_string("multicc/native_session_missing")?
        {
            s.set(c"threadId", null(s)?)?;
        }
        let params = event.optional(c"params")?;
        let event_id = params.optional(c"threadId")?;
        let event_id = if event_id.truthy()? {
            event_id
        } else {
            params.optional(c"thread")?.optional(c"id")?
        };
        if s.get(c"protocol")?.is_string("codex")?
            && !event.optional(c"method")?.is_string("multicc/background")?
            && prop(s, c"threadId")?
            && event_id.truthy()?
            && !event_id.equals(s.get(c"threadId")?)?
        {
            continue;
        }
        let task = read.get(c"taskEvent")?;
        if task.truthy()? {
            safe(s, c"onBackgroundEvent", &[task])?;
        }
        let tid = task.optional(c"task_id")?;
        if tid.truthy()? {
            call(
                s.get(c"nativeTaskIds")?,
                if task.get(c"subtype")?.is_string("codex_task_done")? {
                    c"delete"
                } else {
                    c"add"
                },
                &[tid],
            )?;
        }
        if read.get(c"forward")?.truthy()? {
            let cur = s.get(c"current")?;
            if cur.truthy()? {
                cur.set(
                    c"eventCount",
                    num(s, cur.get(c"eventCount")?.number()? + 1.)?,
                )?;
                safe(cur, c"onEvent", &[event])?;
            }
        }
        if read.get(c"nativeId")?.truthy()? {
            s.set(c"threadId", read.get(c"nativeId")?)?;
        }
        if !read.get(c"background")?.undefined()? {
            background(s, read.get(c"background")?)?;
        }
        if read.get(c"retire")?.truthy()? {
            set(s, c"recycleRequested", true)?;
        }
        if read.get(c"done")?.truthy()? {
            finish(s, event)?;
        }
    }
    Ok(())
}

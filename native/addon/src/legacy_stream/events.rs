use super::*;

fn warn(s: L<'_>, message: &str) -> Result<()> {
    let name = fold_string(s.get(c"name")?)?;
    call(
        s.global()?.get(c"console")?,
        c"warn",
        &[text(
            s,
            &format!("[multicc/chat-stream] [{name}] {message}"),
        )?],
    )?;
    Ok(())
}
fn increment(obj: L<'_>, key: &CStr) -> Result<f64> {
    let n = obj.get(key)?.number_value()?.unwrap_or_default() + 1.;
    obj.set(key, num(obj, n)?)?;
    Ok(n)
}
fn rotate<'a>(s: L<'a>, target: L<'a>, next: L<'a>) -> Result<()> {
    let previous = s.get(c"sessionId")?;
    increment(target, c"resumeRecoveryAttempt")?;
    set_bool(target, c"firstByteReported", false)?;
    s.set(c"sessionId", next)?;
    set_bool(s, c"started", false)?;
    s.set(c"stderrTail", text(s, "")?)?;
    set_bool(s, c"recycleRequested", false)?;
    s.set(c"recycleReason", text(s, "")?)?;
    quiet(s, c"onNewSessionId", &[next])?;
    s.catch(|| {
        let r = trigger(
            s,
            c"onResumeTargetMissing",
            &[fields(
                s,
                &[("previousSessionId", previous), ("sessionId", next)],
            )?],
        )?;
        let replacement = if r.string()?.is_some() {
            r
        } else {
            r.optional(c"text")?
        };
        if replacement.string()?.is_some() && call(replacement, c"trim", &[])?.truthy()? {
            target.set(c"text", replacement)?;
        }
        Ok(())
    })?;
    warn(
        s,
        "resume target missing; rotating native session and retrying",
    )
}
fn decision<'a>(s: L<'a>, e: L<'a>, cur: L<'a>, target: L<'a>) -> Result<L<'a>> {
    let count = if cur.truthy()? {
        cur.get(c"eventCount")?
    } else {
        num(s, 0.)?
    };
    port(
        s,
        c"decideMissingResume",
        &[fields(
            s,
            &[
                ("event", e),
                (
                    "lastSpawnWasResume",
                    flag(s, prop(s, c"lastSpawnWasResume")?)?,
                ),
                ("forwardedEventCount", count),
                (
                    "attempt",
                    fallback(target.get(c"resumeRecoveryAttempt")?, V::Number(0.))?,
                ),
            ],
        )?],
    )
}
fn recover_resume<'a>(s: L<'a>, e: L<'a>) -> Result<bool> {
    let cur = s.get(c"current")?;
    let q = s.get(c"queue")?;
    let target = if cur.truthy()? {
        cur
    } else if !prop(s, c"busy")? {
        q.get_key(num(s, 0.)?)?
    } else {
        null(s)?
    };
    if !target.truthy()? {
        return Ok(false);
    }
    let decision = decision(s, e, cur, target)?;
    if !decision.get(c"action")?.is_string("rotate")? {
        return Ok(false);
    }
    if cur.truthy()? {
        s.set(c"current", null(s)?)?;
        set_bool(s, c"busy", false)?;
    }
    rotate(s, target, decision.get(c"nextSessionId")?)?;
    if cur.truthy()? {
        call(q, c"unshift", &[cur])?;
    }
    if alive(s)? {
        process::recycle(s)?;
    } else {
        s.set(c"proc", null(s)?)?;
        set_bool(s, c"recycling", false)?;
        later_pump(s)?;
    }
    Ok(true)
}
fn dispose(cur: L<'_>) -> Result<()> {
    let h = cur.optional(c"hold")?;
    if !h.nullish()? {
        call(h, c"dispose", &[])?;
    }
    Ok(())
}
fn finish<'a>(s: L<'a>, event: L<'a>) -> Result<()> {
    if !current(s)? {
        return Ok(());
    }
    set_bool(s, c"started", true)?;
    let cur = s.get(c"current")?;
    dispose(cur)?;
    s.set(c"current", null(s)?)?;
    set_bool(s, c"busy", false)?;
    if cur.truthy()? {
        trigger(cur, c"resolve", &[fields(s, &[("result", event)])?])?;
    }
    arm_idle(s)?;
    dispatch::pump(s)
}
fn hold<'a>(s: L<'a>, cur: L<'a>, event: L<'a>) -> Result<bool> {
    let mut hold = cur.get(c"hold")?;
    if !hold.truthy()? {
        let options = spread(s.get(c"backgroundHold")?)?;
        let ctx = fields(s, &[("s", s), ("cur", cur)])?;
        options.set(
            c"hasBackground",
            function(s, "hasBackground", 0, 0, |s, _| flag(s, bg(s)?))?,
        )?;
        options.set(c"onCapReached",function(s,"capReached",1,1,|s,a|{
            let minutes=(a[0].number_value()?.unwrap_or(0.)/60_000.).round();
            warn(s,&format!("background work still owns this turn after {minutes} min of holding; the turn stays open until that work ends or the user cancels"))?;undef(s)
        })?)?;
        options.set(
            c"release",
            function(ctx, "release", 1, 1, |ctx, a| {
                let s = ctx.get(c"s")?;
                let cur = ctx.get(c"cur")?;
                if current(s)? && s.get(c"current")?.equals(cur)? {
                    quiet(cur, c"onEvent", &[a[0]])?;
                    finish(s, a[0])?;
                }
                undef(s)
            })?,
        )?;
        hold = port(s, c"createBackgroundHold", &[options])?;
        cur.set(c"hold", hold)?;
    }
    call(hold, c"start", &[event])?.truthy()
}
pub(super) fn stdout<'a>(s: L<'a>, chunk: L<'a>) -> Result<()> {
    let cur = s.get(c"current")?;
    if cur.truthy()? && !prop(cur, c"firstByteReported")? && callable(cur.get(c"onTiming")?)? {
        set_bool(cur, c"firstByteReported", true)?;
        quiet(cur, c"onTiming", &[text(s, "firstByte")?])?;
    }
    let newline = text(s, "\n")?;
    let buf = call(
        s.get(c"lineBuf")?,
        c"concat",
        &[call(chunk, c"toString", &[])?],
    )?;
    s.set(c"lineBuf", buf)?;
    loop {
        let buf = s.get(c"lineBuf")?;
        let index = call(buf, c"indexOf", &[newline])?
            .number_value()?
            .unwrap_or(-1.);
        if index < 0. {
            break;
        }
        let line = call(buf, c"slice", &[num(s, 0.)?, num(s, index)?])?;
        s.set(c"lineBuf", call(buf, c"slice", &[num(s, index + 1.)?])?)?;
        if !call(line, c"trim", &[])?.truthy()? {
            continue;
        }
        let Some(evt) = s.catch(|| json_call(s, c"parse", line))? else {
            let n = increment(s, c"jsonlParseErrors")?;
            if n <= 5. {
                warn(
                    s,
                    &format!(
                        "malformed JSONL line dropped (#{n}, {} bytes)",
                        fold_string(line.get_key(text(s, "length")?)?)?
                    ),
                )?;
            }
            continue;
        };
        let control = s.get(c"monitorControl")?;
        if control.truthy()? && call(control, c"accept", &[evt])?.truthy()? {
            continue;
        }
        let cur = s.get(c"current")?;
        let h = cur.optional(c"hold")?;
        if h.optional(c"held")?.truthy()? && call(h, c"observe", &[evt])?.truthy()? {
            continue;
        }
        if port(s, c"isMonitorHandoffResult", &[evt])?.truthy()? {
            continue;
        }
        if evt.get(c"type")?.is_string("result")? && recover_resume(s, evt)? {
            return Ok(());
        }
        if cur.truthy()? {
            increment(cur, c"eventCount")?;
            if port(s, c"isMainResult", &[evt])?.truthy()? && hold(s, cur, evt)? {
                continue;
            }
            quiet(cur, c"onEvent", &[evt])?;
        }
        if prop(s, c"onBackgroundEvent")?
            && !prop(s, c"recycling")?
            && evt.get(c"type")?.is_string("system")?
        {
            let subtype = fold_string(fallback(evt.get(c"subtype")?, V::from(""))?)?;
            if matches!(
                subtype.as_str(),
                "task_started"
                    | "task_progress"
                    | "task_updated"
                    | "task_notification"
                    | "background_tasks_changed"
            ) {
                quiet(s, c"onBackgroundEvent", &[evt])?;
                if !prop(s, c"busy")? && !has_queue(s)? {
                    arm_idle(s)?;
                }
            }
        }
        if port(s, c"isMainResult", &[evt])?.truthy()? {
            finish(s, evt)?;
        }
    }
    Ok(())
}
pub(super) fn exit<'a>(s: L<'a>, code: L<'a>, signal: L<'a>, err: L<'a>) -> Result<()> {
    clear_idle(s)?;
    let busy = s.get(c"busy")?;
    let cur = s.get(c"current")?;
    dispose(cur)?;
    s.set(c"proc", null(s)?)?;
    set_bool(s, c"busy", false)?;
    s.set(c"current", null(s)?)?;
    set_bool(s, c"recycling", false)?;
    s.set(c"spawnedFingerprint", null(s)?)?;
    s.set(c"spawnedVault", null(s)?)?;
    let tail = s.get(c"stderrTail")?;
    let stderr = call(tail, c"trim", &[])?;
    let queue = s.get(c"queue")?;
    let target = if cur.truthy()? {
        cur
    } else {
        queue.get_key(num(s, 0.)?)?
    };
    if target.truthy()? && stderr.truthy()? {
        let event = fields(
            s,
            &[
                ("type", text(s, "result")?),
                ("is_error", flag(s, true)?),
                ("errors", list(s, &[stderr])?),
            ],
        )?;
        let d = decision(s, event, cur, target)?;
        if d.get(c"action")?.is_string("rotate")? {
            rotate(s, target, d.get(c"nextSessionId")?)?;
            if cur.truthy()? {
                call(queue, c"unshift", &[cur])?;
            }
            return later_pump(s);
        }
    }
    if fold_string(stderr)?
        .to_ascii_lowercase()
        .contains("already in use")
    {
        let id = port(s, c"randomUUID", &[])?;
        s.set(c"sessionId", id)?;
        set_bool(s, c"started", false)?;
        s.set(c"stderrTail", text(s, "")?)?;
        quiet(s, c"onNewSessionId", &[id])?;
        if cur.truthy()? {
            call(queue, c"unshift", &[cur])?;
        }
        return later_pump(s);
    }
    if busy.truthy()? && cur.truthy()? && callable(cur.get(c"reject")?)? {
        let cause = if err.truthy()? {
            s.global()?
                .get(c"Error")?
                .construct(&[err.get(c"message")?])?
        } else {
            let sig = if signal.truthy()? {
                format!("/{}", fold_string(signal)?)
            } else {
                String::new()
            };
            let end = call(tail, c"slice", &[num(s, -200.)?])?;
            error_value(
                s,
                &format!(
                    "stream proc exited code={}{sig}: {}",
                    fold_string(code)?,
                    fold_string(end)?
                ),
            )?
        };
        call(cur, c"reject", &[cause])?;
    }
    quiet(
        s,
        c"onExit",
        &[fields(
            s,
            &[
                ("code", code),
                ("signal", signal),
                ("err", fallback(err, V::Null)?),
                ("wasBusy", busy),
            ],
        )?],
    )?;
    dispatch::pump(s)
}

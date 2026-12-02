use super::*;
fn finish<'a>(s: L<'a>, run: L<'a>, item: L<'a>, event: L<'a>) -> Result<()> {
    set(s, c"started", true)?;
    set(item, c"finishing", true)?;
    let f = ctx(s, run, item)?;
    f.set(c"event", event)?;
    let p = then(item.optional(c"pumpFinished")?, f, |f, _| {
        f.get(c"item")?.optional(c"interrupt")
    })?;
    let p = then(p, f, |f, _| {
        let p = async_result(f, || opt(f.get(c"run")?.optional(c"relay")?, c"drain", &[]))?;
        recover(p, f, |f, a| {
            if a[0].optional(c"code")?.is_string("SDK_ROUTE_BUSY")?
                && bg(f.get(c"state")?)?
                && !yes(f.get(c"item")?, c"cancelled")?
            {
                undef(f)
            } else {
                Err(a[0].throw_error())
            }
        })
    })?;
    let p = then(p, f, |f, _| {
        let s = f.get(c"state")?;
        let item = f.get(c"item")?;
        if s.get(c"run")?.equals(f.get(c"run")?)? {
            settle(
                s,
                item,
                if yes(item, c"cancelled")? {
                    interrupted(s)?
                } else {
                    null(s)?
                },
                f.get(c"event")?,
            )?;
        }
        undef(f)
    })?;
    ignored(f, || {
        recover(p, f, |f, a| {
            f.set(c"failure", a[0])?;
            then(lifecycle::stop(f.get(c"state")?)?, f, |f, _| {
                settle(
                    f.get(c"state")?,
                    f.get(c"item")?,
                    f.get(c"failure")?,
                    undef(f)?,
                )?;
                undef(f)
            })
        })
    })?;
    Ok(())
}
fn rotate<'a>(s: L<'a>, run: L<'a>, item: L<'a>, decision: L<'a>) -> Result<L<'a>> {
    if !s.get(c"run")?.equals(run)? {
        return undef(s);
    }
    item.set(
        c"resumeRecoveryAttempt",
        num(s, n(item, c"resumeRecoveryAttempt")? + 1.)?,
    )?;
    let f = ctx(s, run, item)?;
    f.set(c"previous", s.get(c"cfg")?.get(c"sessionId")?)?;
    f.set(c"next", decision.get(c"nextSessionId")?)?;
    then(lifecycle::stop(s)?, f, |f, _| {
        let s = f.get(c"state")?;
        let item = f.get(c"item")?;
        if yes(s, c"disposed")? || yes(item, c"cancelled")? {
            if s.get(c"current")?.equals(item)? {
                s.set(c"current", null(s)?)?;
                call(item, c"reject", &[interrupted(s)?])?;
            }
            return undef(s);
        }
        let cfg = item.get(c"cfg")?;
        let id = f.get(c"next")?;
        cfg.set(c"sessionId", id)?;
        set(cfg, c"resume", false)?;
        if yes(s, c"nextCfg")? && !s.get(c"nextCfg")?.equals(cfg)? {
            s.get(c"nextCfg")?.set(c"sessionId", id)?;
        }
        set(s, c"started", false)?;
        safe(cfg, c"onNewSessionId", &[id])?;
        let recovery = safe(
            cfg,
            c"onResumeTargetMissing",
            &[fields(
                s,
                &[
                    ("previousSessionId", f.get(c"previous")?),
                    ("sessionId", id),
                ],
            )?],
        )?;
        let replacement = if recovery.kind()? == sys::ValueType::napi_string {
            recovery
        } else {
            recovery.optional(c"text")?
        };
        if replacement.kind()? == sys::ValueType::napi_string
            && !fold_string(replacement)?.trim().is_empty()
        {
            item.set(c"text", replacement)?;
        }
        set(item, c"firstByte", false)?;
        set(item, c"sent", false)?;
        item.set(c"epoch", num(s, n(item, c"epoch")? + 1.)?)?;
        if s.get(c"current")?.equals(item)? {
            s.set(c"current", null(s)?)?;
        }
        call(s.get(c"queue")?, c"unshift", &[item])?;
        safe(s.global()?.get(c"console")?,c"warn",&[text(s,"[multicc/claude-sdk-stream] resume target missing; rotating native session and retrying")?])?;
        later(s)?;
        undef(s)
    })
}
fn decision<'a>(s: L<'a>, item: L<'a>, event: L<'a>) -> Result<L<'a>> {
    port(
        s,
        c"decideMissingResume",
        &[fields(
            s,
            &[
                ("event", event),
                (
                    "lastSpawnWasResume",
                    flag(s, s.get(c"cfg")?.get(c"resume")?.is_true()?)?,
                ),
                ("forwardedEventCount", num(s, n(item, c"eventCount")?)?),
                ("attempt", num(s, n(item, c"resumeRecoveryAttempt")?)?),
            ],
        )?],
    )
}
fn collision(s: L<'_>) -> Result<L<'_>> {
    fields(
        s,
        &[
            ("action", text(s, "rotate")?),
            ("nextSessionId", port(s, c"randomUUID", &[])?),
        ],
    )
}
fn notice(event: L<'_>) -> Result<String> {
    let mut parts = Vec::new();
    for k in [c"result", c"error"] {
        let v = event.optional(k)?;
        if v.kind()? == sys::ValueType::napi_string {
            parts.push(fold_string(v)?);
        } else if k == c"error" {
            let m = v.optional(c"message")?;
            if m.kind()? == sys::ValueType::napi_string {
                parts.push(fold_string(m)?);
            }
        }
    }
    let errors = event.optional(c"errors")?;
    if errors.is_array()? {
        errors.for_each(|v| {
            if v.kind()? == sys::ValueType::napi_string {
                parts.push(fold_string(v)?);
            }
            Ok(())
        })?;
    }
    Ok(parts.join("\n"))
}
fn consume<'a>(run: L<'a>, event: L<'a>) -> Result<L<'a>> {
    let s = run.get(c"state")?;
    if !s.get(c"run")?.equals(run)? || yes(s, c"disposed")? {
        return undef(run);
    }
    let item = s.get(c"current")?;
    let kind = fold_string(fallback(event.get(c"type")?, "".into())?)?;
    if kind == "system" {
        let subtype = fold_string(fallback(event.get(c"subtype")?, "".into())?)?;
        if subtype == "init" {
            if yes(event, c"session_id")?
                && !event
                    .get(c"session_id")?
                    .equals(s.get(c"cfg")?.get(c"sessionId")?)?
            {
                return Err(error_value(s, "SDK native session identity changed")?.throw_error());
            }
            set(s, c"started", true)?;
        }
        if matches!(
            subtype.as_str(),
            "task_started"
                | "task_progress"
                | "task_updated"
                | "task_notification"
                | "background_tasks_changed"
        ) {
            safe(s.get(c"cfg")?, c"onBackgroundEvent", &[event])?;
            arm_idle(s)?;
        }
    }
    let live = item.truthy()? && yes(item, c"sent")? && !yes(item, c"finishing")?;
    if live
        && yes(item.optional(c"hold")?, c"held")?
        && call(item.get(c"hold")?, c"observe", &[event])?.truthy()?
    {
        return undef(s);
    }
    if port(s, c"isMonitorHandoffResult", &[event])?.truthy()? {
        return undef(s);
    }
    if item.truthy()? && !yes(item, c"finishing")? && !yes(item, c"cancelled")? && kind == "result"
    {
        let d = decision(s, item, event)?;
        if d.get(c"action")?.is_string("rotate")? {
            return rotate(s, run, item, d);
        }
        if event.get(c"is_error")?.is_true()?
            && n(item, c"eventCount")? == 0.
            && n(item, c"resumeRecoveryAttempt")? < 2.
            && notice(event)?.to_lowercase().contains("already in use")
        {
            return rotate(s, run, item, collision(s)?);
        }
    }
    if !live {
        return undef(s);
    }
    if !yes(item, c"firstByte")? {
        set(item, c"firstByte", true)?;
        safe(item, c"onTiming", &[text(s, "firstByte")?])?;
    }
    let main = port(s, c"isMainResult", &[event])?.truthy()?;
    if main && !yes(item, c"cancelled")? {
        set(s, c"started", true)?;
        if !yes(item, c"hold")? {
            let f = ctx(s, run, item)?;
            let cfg = spread(s.get(c"cfg")?.get(c"backgroundHold")?)?;
            cfg.set(
                c"hasBackground",
                function(s, "hasBackground", 0, 0, |s, _| flag(s, bg(s)?))?,
            )?;
            cfg.set(
                c"onCapReached",
                function(s, "onCapReached", 1, 1, |s, a| {
                    safe(s.get(c"cfg")?, c"onHoldCap", a)
                })?,
            )?;
            cfg.set(
                c"onBoundary",
                function(item, "onBoundary", 1, 1, |item, a| {
                    safe(item, c"onEvent", a)
                })?,
            )?;
            cfg.set(
                c"release",
                function(f, "release", 1, 1, |f, a| {
                    let s = f.get(c"state")?;
                    let item = f.get(c"item")?;
                    let run = f.get(c"run")?;
                    if s.get(c"run")?.equals(run)?
                        && s.get(c"current")?.equals(item)?
                        && !yes(item, c"finishing")?
                    {
                        safe(item, c"onEvent", a)?;
                        finish(s, run, item, a[0])?;
                    }
                    undef(f)
                })?,
            )?;
            item.set(c"hold", port(s, c"createBackgroundHold", &[cfg])?)?;
        }
        if call(item.get(c"hold")?, c"start", &[event])?.truthy()? {
            return undef(s);
        }
    }
    if !yes(item, c"cancelled")? {
        safe(item, c"onEvent", &[event])?;
        if matches!(
            kind.as_str(),
            "assistant" | "stream_event" | "user" | "result"
        ) {
            item.set(c"eventCount", num(s, n(item, c"eventCount")? + 1.)?)?;
        }
    }
    if main {
        finish(s, run, item, event)?;
    }
    undef(s)
}
fn end(run: L<'_>) -> Result<L<'_>> {
    let s = run.get(c"state")?;
    if !s.get(c"run")?.equals(run)? {
        return undef(s);
    }
    let mut failure = if yes(run, c"streamError")? {
        run.get(c"streamError")?
    } else {
        error_value(s, "Claude Agent SDK stream ended before the next turn")?
    };
    if !yes(run, c"stderr")? {
        let tail = safe(run.optional(c"lane")?, c"stderrTail", &[])?;
        run.set(
            c"stderr",
            if tail.truthy()? {
                tail
            } else {
                fallback(run.optional(c"stderr")?, "".into())?
            },
        )?;
    }
    let tail = fold_string(fallback(run.optional(c"stderr")?, "".into())?)?;
    let tail = tail.trim();
    if !tail.is_empty() {
        let e = error_value(
            s,
            &format!("{}\n{}", fold_string(failure.get(c"message")?)?, tail),
        )?;
        e.set(c"code", failure.optional(c"code")?)?;
        failure = e;
    }
    let item = s.get(c"current")?;
    if item.truthy()?
        && !yes(item, c"cancelled")?
        && n(item, c"eventCount")? == 0.
        && n(item, c"resumeRecoveryAttempt")? < 2.
        && !tail.is_empty()
    {
        let event = fields(
            s,
            &[
                ("type", text(s, "result")?),
                ("is_error", flag(s, true)?),
                ("errors", list(s, &[text(s, tail)?])?),
            ],
        )?;
        let d = s.catch(|| decision(s, item, event))?.unwrap_or(null(s)?);
        if d.optional(c"action")?.is_string("rotate")? {
            return rotate(s, run, item, d);
        }
        if tail.to_lowercase().contains("already in use") {
            return rotate(s, run, item, collision(s)?);
        }
    }
    let f = fields(s, &[("state", s), ("failure", failure)])?;
    then(lifecycle::stop(s)?, f, |f, _| {
        let s = f.get(c"state")?;
        if yes(s, c"current")? {
            settle(s, s.get(c"current")?, f.get(c"failure")?, undef(s)?)?;
        }
        undef(s)
    })
}
pub(super) fn drain(run: L<'_>) -> Result<()> {
    if !yes(run, c"consuming")? || yes(run, c"draining")? {
        return Ok(());
    }
    let s = run.get(c"state")?;
    if !s.get(c"run")?.equals(run)? || yes(s, c"disposed")? {
        return Ok(());
    }
    set(run, c"draining", true)?;
    let p = async_result(run, || {
        if yes(run.get(c"queue")?, c"length")? {
            consume(run, call(run.get(c"queue")?, c"shift", &[])?)
        } else if yes(run, c"ended")? {
            set(run, c"consuming", false)?;
            end(run)
        } else {
            undef(run)
        }
    })?;
    let p = recover(p, run, |run, a| {
        run.set(c"streamError", a[0])?;
        set(run, c"consuming", false)?;
        end(run)
    })?;
    ignored(run, || {
        finalizer(p, run, |run, _| {
            set(run, c"draining", false)?;
            if yes(run.get(c"queue")?, c"length")? || yes(run, c"ended")? {
                drain(run)?;
            }
            undef(run)
        })
    })?;
    Ok(())
}
fn hook<'a>(run: L<'a>, request: L<'a>, input: L<'a>) -> Result<()> {
    let f = fields(run, &[("run", run), ("request", request), ("input", input)])?;
    let p = async_result(f, || {
        if !yes(run, c"admission")? {
            return fields(run, &[]);
        }
        let deadline = run.global()?.get(c"Promise")?.construct(&[function(
            f,
            "hookDeadline",
            1,
            1,
            |f, a| {
                f.set(c"resolve", a[0])?;
                let ms = null_default(
                    f.get(c"run")?
                        .get(c"state")?
                        .get(c"cfg")?
                        .get(c"hookTimeoutMs")?,
                    V::Number(25000.),
                )?;
                f.set(
                    c"timer",
                    timeout(
                        f,
                        function(f, "allow", 0, 0, |f, _| {
                            call(f, c"resolve", &[fields(f, &[])?])
                        })?,
                        ms,
                        true,
                    )?,
                )?;
                undef(f)
            },
        )?])?;
        let admitted = run.get(c"admission")?.call_plain(&[input]);
        let p = match admitted {
            Ok(v) => call(
                run.global()?.get(c"Promise")?,
                c"race",
                &[list(run, &[v, deadline])?],
            )?,
            Err(e) => {
                call(f.global()?, c"clearTimeout", &[f.optional(c"timer")?])?;
                return Err(e);
            }
        };
        finalizer(p, f, |f, _| {
            call(f.global()?, c"clearTimeout", &[f.optional(c"timer")?])
        })
    })?;
    let p = then(p, f, |f, a| {
        let run = f.get(c"run")?;
        let id = f.get(c"request")?;
        if !call(run.get(c"cancelledHooks")?, c"has", &[id])?.truthy()? {
            let response = if a[0].nullish()? {
                fields(f, &[])?
            } else {
                a[0]
            };
            safe(
                run.get(c"lane")?,
                c"respondControl",
                &[id, json_call(f, c"stringify", response)?],
            )?;
        }
        undef(f)
    })?;
    ignored(f, || {
        recover(p, f, |f, a| {
            let run = f.get(c"run")?;
            let id = f.get(c"request")?;
            if !call(run.get(c"cancelledHooks")?, c"has", &[id])?.truthy()? {
                let e = a[0];
                safe(
                    run.get(c"lane")?,
                    c"respondControlError",
                    &[
                        id,
                        string(if yes(e, c"message")? {
                            e.get(c"message")?
                        } else {
                            e
                        })?,
                    ],
                )?;
            }
            undef(f)
        })
    })?;
    Ok(())
}
pub(super) fn dispatch<'a>(run: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let tuple = a[0];
    let kind = fold_string(tuple.element(0)?)?;
    let a = tuple.element(1)?;
    let b = tuple.element(2)?;
    match kind.as_str() {
        "message" => {
            if !yes(run, c"ended")? {
                match json_call(run, c"parse", a) {
                    Ok(event) => {
                        call(run.get(c"queue")?, c"push", &[event])?;
                    }
                    Err(e) => {
                        run.set(
                            c"streamError",
                            run.exception_value()?
                                .unwrap_or(error_value(run, &e.reason)?),
                        )?;
                        set(run, c"ended", true)?;
                    }
                }
                drain(run)?;
            }
        }
        "hook_callback" => {
            let input = run
                .catch(|| json_call(run, c"parse", b))?
                .unwrap_or(fields(run, &[])?);
            hook(run, a, input)?;
        }
        "control_cancel" => {
            call(run.get(c"cancelledHooks")?, c"add", &[a])?;
        }
        "error" => {
            run.set(
                c"streamError",
                error_value(
                    run,
                    &fold_string(fallback(a, "Claude Code protocol error".into())?)?,
                )?,
            )?;
            set(run, c"ended", true)?;
            drain(run)?;
        }
        "exit" => {
            let meta = run
                .catch(|| json_call(run, c"parse", b))?
                .unwrap_or(fields(run, &[])?);
            if yes(meta, c"stderrTail")? {
                run.set(c"stderr", meta.get(c"stderrTail")?)?;
            }
            run.set(
                c"exitCode",
                if a.is_string("")? {
                    null(run)?
                } else {
                    run.global()?.get(c"Number")?.call_plain(&[a])?
                },
            )?;
            run.set(c"exitSignal", null_default(meta.get(c"signal")?, V::Null)?)?;
            safe(run, c"resolveExit", &[])?;
            set(run, c"ended", true)?;
            drain(run)?;
        }
        _ => {}
    }
    undef(run)
}

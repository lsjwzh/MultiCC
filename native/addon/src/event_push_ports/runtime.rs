//! Push runtime lifecycle; stale timer and classifier generations cannot change state.
use super::{runtime_classify as classify, runtime_notify as notify, runtime_text, util::*};
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    let out = methods(
        p,
        &[
            ("createPushRuntime", 1, |p, a| create(p, a[0])),
            ("stripAnsi", 1, |_, a| runtime_text::strip(a[0])),
            ("redactClassifierTail", 1, |_, a| runtime_text::redact(a[0])),
        ],
    )?;
    out.set(c"CLASSIFY_PROMPT", root(p)?.get(c"classifyPrompt")?)?;
    out.set(c"PUSH_ANSI_RE", regex(p, runtime_text::ANSI, "g")?)?;
    for (key, v) in [
        (c"DEFAULT_COOLDOWN_MS", 8000.),
        (c"DEFAULT_IDLE_MS", 6000.),
        (c"DEFAULT_MIN_CHARS", 80.),
    ] {
        out.set(key, num(p, v)?)?;
    }
    Ok(out)
}
fn assert_deps(options: L<'_>) -> Result<()> {
    if !options.truthy()? || !object(options)? {
        return Err(options.type_error("push runtime options required"));
    }
    for key in [
        c"getAuxQueue",
        c"getTaskState",
        c"setTaskState",
        c"parseClassifyResult",
        c"dispatchStateAction",
    ] {
        if !callable(options.get(key)?)? {
            return Err(
                options.type_error(&format!("push runtime missing: {}", key.to_str().unwrap()))
            );
        }
    }
    for key in [
        c"sessions",
        c"persistedSessions",
        c"workspaceClients",
        c"chatSessions",
    ] {
        let v = options.get(key)?;
        if !v.truthy()? || !callable(v.get(c"get")?)? {
            return Err(options.type_error(&format!(
                "push runtime missing map: {}",
                key.to_str().unwrap()
            )));
        }
    }
    let push = options.get(c"push")?;
    if !push.truthy()? || !push.get(c"subscriptions")?.truthy()? || !push.get(c"cfg")?.truthy()? {
        return Err(options.type_error("push runtime missing push service"));
    }
    for key in [
        c"saveSubscriptions",
        c"sendPushToAll",
        c"sendBarkNotification",
        c"sendWebhookNotification",
    ] {
        if !callable(push.get(key)?)? {
            return Err(
                options.type_error(&format!("push service missing: {}", key.to_str().unwrap()))
            );
        }
    }
    let business = or(options.get(c"businessPush")?, push.get(c"businessPush")?)?;
    if !business.truthy()? || !callable(business.get(c"notify")?)? {
        return Err(options.type_error("push runtime missing business push service"));
    }
    Ok(())
}
fn create<'a>(p: L<'a>, options: L<'a>) -> Result<L<'a>> {
    assert_deps(options)?;
    let state = pick(
        options,
        &[
            c"push",
            c"sessions",
            c"persistedSessions",
            c"workspaceClients",
            c"getAuxQueue",
            c"getTaskState",
            c"setTaskState",
            c"parseClassifyResult",
            c"dispatchStateAction",
            c"chatSessions",
        ],
    )?;
    state.set(c"ports", root(p)?)?;
    state.set(
        c"logger",
        or(options.get(c"logger")?, p.global()?.get(c"console")?)?,
    )?;
    state.set(
        c"now",
        or(options.get(c"now")?, p.global()?.get(c"Date")?.get(c"now")?)?,
    )?;
    state.set(
        c"timers",
        or(
            options.get(c"timers")?,
            pick(p.global()?, &[c"setTimeout", c"clearTimeout"])?,
        )?,
    )?;
    for (key, value) in [
        (c"idleMs", 6000.),
        (c"minChars", 80.),
        (c"cooldownMs", 8000.),
    ] {
        state.set(key, coalesce(options.get(key)?, num(p, value)?)?)?;
    }
    state.set(c"monitors", map(p)?)?;
    state.set(c"stopped", flag(p, false)?)?;
    state.set(c"generation", num(p, 0.)?)?;
    call(
        registry(p)?,
        c"setTaskLookup",
        &[function(state, "", 1, 1, task_lookup)?],
    )?;
    methods(
        state,
        &[
            ("onOutput", 2, on_output),
            ("onInput", 1, on_input),
            ("notify", 4, notify::notify),
            ("notifyHost", 1, notify::host),
            ("cleanup", 1, |p, a| flag(p, cleanup(p, a[0])?)),
            ("stop", 0, |p, _| {
                if p.get(c"stopped")?.truthy()? {
                    return undef(p);
                }
                p.set(c"stopped", flag(p, true)?)?;
                increment(p, c"generation")?;
                p.get(c"monitors")?.for_each(|row| {
                    cleanup(p, row.element(0)?)?;
                    Ok(())
                })?;
                undef(p)
            }),
        ],
    )?
    .freeze()
}
pub(super) fn increment<'a>(p: L<'a>, key: &std::ffi::CStr) -> Result<L<'a>> {
    let n = num(p, p.get(key)?.number()? + 1.)?;
    p.set(key, n)?;
    Ok(n)
}
pub(super) fn warn<'a>(p: L<'a>, label: &str, error: L<'a>) -> Result<()> {
    let message = if error.truthy()? {
        error.get(c"message")?
    } else {
        error
    };
    let safe = call(
        root(p)?.get(c"publicSafety")?,
        c"sanitizePublicText",
        &[message, text(p, "push runtime failed")?],
    )?;
    log(
        p.get(c"logger")?,
        c"warn",
        &[cat(
            p,
            &[
                text(p, "[multicc/push] ")?,
                text(p, label)?,
                text(p, ": ")?,
                safe,
            ],
        )?],
    )
}
pub(super) fn init<'a>(p: L<'a>, sid: L<'a>) -> Result<L<'a>> {
    let old = get(p.get(c"monitors")?, sid)?;
    if old.truthy()? {
        return Ok(old);
    }
    let m = fields(
        p,
        &[
            ("state", text(p, "idle")?),
            ("chars", num(p, 0.)?),
            ("recentText", text(p, "")?),
            ("idleTimer", null(p)?),
            ("timerGeneration", num(p, 0.)?),
            ("classifyPending", flag(p, false)?),
            ("classifyGeneration", num(p, 0.)?),
            ("lastPushTime", num(p, 0.)?),
        ],
    )?;
    put(p.get(c"monitors")?, sid, m)?;
    Ok(m)
}
fn clear_timer<'a>(p: L<'a>, m: L<'a>) -> Result<()> {
    if m.get(c"idleTimer")?.truthy()? {
        call(p.get(c"timers")?, c"clearTimeout", &[m.get(c"idleTimer")?])?;
    }
    m.set(c"idleTimer", null(p)?)
}
fn cleanup<'a>(p: L<'a>, sid: L<'a>) -> Result<bool> {
    let m = get(p.get(c"monitors")?, sid)?;
    if !m.truthy()? {
        return Ok(false);
    }
    increment(m, c"timerGeneration")?;
    increment(m, c"classifyGeneration")?;
    clear_timer(p, m)?;
    delete(p.get(c"monitors")?, sid)?;
    Ok(true)
}
fn consumer<'a>(p: L<'a>, sid: L<'a>) -> Result<bool> {
    let push = p.get(c"push")?;
    let fcm = push.get(c"fcmDevices")?;
    if !fcm.nullish()? && call(fcm, c"hasEnabled", &[])?.truthy()? {
        return Ok(true);
    }
    if size(push.get(c"subscriptions")?)? > 0. {
        return Ok(true);
    }
    let bark = if push.get(c"hasBarkDevices")?.truthy()? {
        call(push, c"hasBarkDevices", &[])?
    } else {
        push.get(c"cfg")?.get(c"BARK_URL")?
    };
    if bark.truthy()? || push.get(c"cfg")?.get(c"WEBHOOK_URL")?.truthy()? {
        return Ok(true);
    }
    let channels = push.get(c"channelSubscriptions")?;
    if !channels.nullish()? && call(channels, c"hasEnabled", &[])?.truthy()? {
        return Ok(true);
    }
    if or(
        get(p.get(c"sessions")?, sid)?
            .optional(c"clients")?
            .optional(c"size")?,
        num(p, 0.)?,
    )?
    .number()?
        > 0.
    {
        return Ok(true);
    }
    let dir = get(p.get(c"persistedSessions")?, sid)?.optional(c"dirId")?;
    Ok(dir.truthy()?
        && or(
            get(p.get(c"workspaceClients")?, dir)?.optional(c"size")?,
            num(p, 0.)?,
        )?
        .number()?
            > 0.)
}
fn on_output<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let sid = a[0];
    if p.get(c"stopped")?.truthy()? || !consumer(p, sid)? {
        return flag(p, false);
    }
    let m = init(p, sid)?;
    let data = runtime_text::strip(a[1])?;
    let printable = replace(data, r"\s+", "g", "")?;
    m.set(c"recentText", cat(p, &[m.get(c"recentText")?, data])?)?;
    if length(m.get(c"recentText")?)? > 3000 {
        m.set(c"recentText", slice(m.get(c"recentText")?, -2000., None)?)?;
    }
    if length(printable)? > 0 {
        m.set(
            c"chars",
            add_number(m.get(c"chars")?, length(printable)? as f64)?,
        )?;
        if eq(m.get(c"state")?, "idle")? {
            m.set(c"state", text(p, "active")?)?;
        }
    }
    if m.get(c"idleTimer")?.truthy()? {
        call(p.get(c"timers")?, c"clearTimeout", &[m.get(c"idleTimer")?])?;
    }
    let frame = fields(
        p,
        &[
            ("state", p),
            ("sid", sid),
            ("monitor", m),
            ("timerGeneration", increment(m, c"timerGeneration")?),
            ("generation", p.get(c"generation")?),
        ],
    )?;
    m.set(
        c"idleTimer",
        call(
            p.get(c"timers")?,
            c"setTimeout",
            &[
                function(frame, "", 0, 0, |f, _| {
                    let p = f.get(c"state")?;
                    let m = f.get(c"monitor")?;
                    if !classify::current(f, c"timerGeneration")? || p.get(c"stopped")?.truthy()? {
                        return undef(p);
                    }
                    m.set(c"idleTimer", null(p)?)?;
                    if eq(m.get(c"state")?, "active")?
                        && m.get(c"chars")?.number()? >= p.get(c"minChars")?.number()?
                    {
                        classify::run(
                            p,
                            f.get(c"sid")?,
                            slice(m.get(c"recentText")?, -2000., None)?,
                            m,
                        )?;
                    }
                    m.set(c"state", text(p, "idle")?)?;
                    m.set(c"chars", num(p, 0.)?)?;
                    m.set(c"recentText", text(p, "")?)?;
                    undef(p)
                })?,
                p.get(c"idleMs")?,
            ],
        )?,
    )?;
    flag(p, true)
}
fn on_input<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    if p.get(c"stopped")?.truthy()? {
        return flag(p, false);
    }
    let m = get(p.get(c"monitors")?, a[0])?;
    if m.truthy()? {
        increment(m, c"timerGeneration")?;
        increment(m, c"classifyGeneration")?;
        m.set(c"classifyPending", flag(p, false)?)?;
        m.set(c"state", text(p, "idle")?)?;
        m.set(c"chars", num(p, 0.)?)?;
        m.set(c"recentText", text(p, "")?)?;
        clear_timer(p, m)?;
    }
    let persisted = get(p.get(c"persistedSessions")?, a[0])?;
    if persisted.truthy()? {
        let state = p.get(c"getTaskState")?.call_plain(&[persisted])?;
        if call(
            root(p)?.get(c"classifyVocab")?,
            c"isSettledLetter",
            &[state.get(c"classifyState")?],
        )?
        .truthy()?
        {
            p.get(c"setTaskState")?
                .call_plain(&[a[0], fields(p, &[("classifyState", text(p, "P")?)])?])?;
        }
    }
    flag(p, true)
}
fn task_lookup<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let record = get(p.get(c"persistedSessions")?, a[0])?;
    if !record.truthy()? {
        return null(p);
    }
    let state = or(p.get(c"getTaskState")?.call_plain(&[record])?, obj(p)?)?;
    let cwd = if record.get(c"cwd")?.truthy()? {
        record.get(c"cwd")?
    } else {
        or(
            get(p.get(c"sessions")?, a[0])?.optional(c"cwd")?,
            text(p, "")?,
        )?
    };
    fields(
        p,
        &[
            ("label", string(or(record.get(c"label")?, text(p, "")?)?)?),
            ("project", call(registry(p)?, c"projectName", &[cwd])?),
            ("classifyState", or(state.get(c"classifyState")?, null(p)?)?),
        ],
    )
}

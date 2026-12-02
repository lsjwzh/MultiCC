//! Standard event envelopes, transition dedupe and guarded subscriber delivery.
use super::util::*;

pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    defaulted_methods(p, &[("createEventHub", 0, 1, create)])
}
pub(super) fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let d = default_object(a[0])?;
    let bus = d.get(c"bus")?;
    if !bus.truthy()? || !callable(bus.get(c"on")?)? || !callable(bus.get(c"emit")?)? {
        return Err(p.type_error("event hub dependency missing: bus"));
    }
    let clock = callable_default(d.get(c"now")?, p.global()?.get(c"Date")?.get(c"now")?)?;
    let random = or(
        d.get(c"randomUUID")?,
        root(p)?.get(c"crypto")?.get(c"randomUUID")?,
    )?;
    let logger = or(d.get(c"logger")?, p.global()?.get(c"console")?)?;
    let resolve = callable_default(d.get(c"dirIdOf")?, function(p, "", 0, 0, |p, _| null(p))?)?;
    let conclusion = callable_default(
        d.get(c"conclusionOf")?,
        function(p, "", 0, 0, |p, _| text(p, ""))?,
    )?;
    let state = fields(
        p,
        &[
            ("ports", root(p)?),
            ("bus", bus),
            ("now", clock),
            ("randomUUID", random),
            ("logger", logger),
            ("resolveDir", resolve),
            ("readConclusion", conclusion),
            ("onAchievement", d.get(c"onAchievement")?),
            ("subscribers", set(p)?),
            ("goalMemory", map(p)?),
            ("recent", array(p)?),
            ("seq", num(p, 0.)?),
            ("started", flag(p, false)?),
        ],
    )?;
    state.set(
        c"onStateChanged",
        function(state, "onStateChanged", 3, 3, |p, a| {
            p.catch(|| observe(p, a))?;
            undef(p)
        })?,
    )?;
    state.set(
        c"onTurnComplete",
        function(state, "onTurnComplete", 3, 3, on_turn)?,
    )?;
    defaulted_methods(
        state,
        &[
            ("emit", 2, 4, emit),
            ("observeTaskState", 3, 3, observe),
            ("subscribe", 1, 1, subscribe),
            ("start", 0, 0, start),
            ("stop", 0, 0, stop),
            ("forgetSession", 1, 1, forget),
            ("recent", 0, 1, recent),
        ],
    )?
    .freeze()
}

fn policy(p: L<'_>) -> Result<L<'_>> {
    root(p)?.get(c"eventPolicy")
}
fn allowed(guard: L<'_>) -> Result<bool> {
    if !guard.truthy()? {
        return Ok(true);
    }
    Ok(guard
        .catch(|| guard.call_plain(&[])?.truthy())?
        .unwrap_or(false))
}
fn dispatch<'a>(p: L<'a>, event: L<'a>, guard: L<'a>) -> Result<bool> {
    if !allowed(guard)? {
        return Ok(false);
    }
    let recent = p.get(c"recent")?;
    push(recent, event)?;
    if length(recent)? > 200 {
        call(recent, c"shift", &[])?;
    }
    let snapshot = list(p.get(c"subscribers")?)?;
    for i in 0..length(snapshot)? {
        if !allowed(guard)? {
            break;
        }
        if let Err(error) = snapshot.element(i)?.call_plain(&[event]) {
            let e = caught_value(p, error)?;
            p.catch(|| {
                let logger = p.get(c"logger")?;
                if logger.get(c"warn")?.truthy()? {
                    let message = or(if e.truthy()? { e.get(c"message")? } else { e }, e)?;
                    call(
                        logger,
                        c"warn",
                        &[
                            text(p, "event_subscriber_failed")?,
                            fields(
                                p,
                                &[
                                    ("type", event.get(c"type")?),
                                    ("error", slice(string(message)?, 0., Some(120.))?),
                                ],
                            )?,
                        ],
                    )?;
                }
                undef(p)
            })?;
        }
    }
    Ok(true)
}
fn emit<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    guarded(
        p,
        a[0],
        a[1],
        default_object(a[2])?,
        default_object(a[3])?,
        null(p)?,
    )
}
fn guarded<'a>(
    p: L<'a>,
    kind: L<'a>,
    session: L<'a>,
    data: L<'a>,
    meta: L<'a>,
    guard: L<'a>,
) -> Result<L<'a>> {
    if !contains(policy(p)?.get(c"catalog")?.get(c"EVENT_TYPES")?, kind)? || !allowed(guard)? {
        return null(p);
    }
    let id = p.get(c"randomUUID")?.call_plain(&[])?;
    let seq = num(p, p.get(c"seq")?.number()? + 1.)?;
    p.set(c"seq", seq)?;
    let ts = now(p)?;
    let session_id = or(session, null(p)?)?;
    let dir_id = or(p.get(c"resolveDir")?.call_plain(&[session])?, null(p)?)?;
    let frozen = spread(data)?.freeze()?;
    let depth = if integer(meta.get(c"depth")?)? {
        meta.get(c"depth")?
    } else {
        num(p, 0.)?
    };
    let origin = or(meta.get(c"origin")?, null(p)?)?;
    let event = fields(
        p,
        &[
            ("eventId", id),
            ("seq", seq),
            ("ts", ts),
            ("type", kind),
            ("sessionId", session_id),
            ("dirId", dir_id),
            ("data", frozen),
            ("depth", depth),
            ("origin", origin),
        ],
    )?
    .freeze()?;
    if dispatch(p, event, guard)? {
        Ok(event)
    } else {
        null(p)
    }
}
fn observe<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let emitted = array(p)?;
    let transitions = policy(p)?.get(c"transitions")?;
    let Some(derived) = p.catch(|| call(transitions, c"deriveTaskEvents", &[a[1], a[2]]))? else {
        return Ok(emitted);
    };
    let after = call(transitions, c"letterOf", &[a[2]])?;
    if !call(
        root(p)?.get(c"classifyVocab")?,
        c"isTerminalLetter",
        &[after],
    )?
    .truthy()?
    {
        delete(p.get(c"goalMemory")?, a[0])?;
    }
    let mut conclusion = null(p)?;
    for i in 0..length(derived)? {
        let item = derived.element(i)?;
        let kind = item.get(c"type")?;
        if eq(kind, "task.goal_resolved")?
            || eq(kind, "task.achieved")?
            || eq(kind, "task.needs_interaction")?
        {
            let key = cat(
                p,
                &[
                    call(transitions, c"segmentKey", &[a[2]])?,
                    text(p, ":")?,
                    kind,
                    text(p, ":")?,
                    item.get(c"data")?.get(c"to")?,
                ],
            )?;
            let memory = p.get(c"goalMemory")?;
            let mut memo = get(memory, a[0])?;
            if !memo.truthy()? {
                memo = set(p)?;
            }
            if has(memo, key)? {
                continue;
            }
            call(memo, c"add", &[key])?;
            put(memory, a[0], memo)?;
        }
        let mut data = item.get(c"data")?;
        let envelope = policy(p)?.get(c"envelope")?;
        if has(envelope.get(c"CONCLUSION_EVENTS")?, kind)? {
            if conclusion.kind()? == sys::ValueType::napi_null {
                conclusion = p
                    .catch(|| or(p.get(c"readConclusion")?.call_plain(&[a[0]])?, text(p, "")?))?
                    .unwrap_or(text(p, "")?);
            }
            data = copy(
                data,
                &[
                    ("conclusion", conclusion),
                    ("summary", call(envelope, c"summaryOf", &[a[2]])?),
                ],
            )?;
        }
        let event = guarded(p, kind, a[0], data, obj(p)?, null(p)?)?;
        if event.truthy()? {
            push(emitted, event)?;
            let on_achievement = p.get(c"onAchievement")?;
            if eq(kind, "task.achieved")? && callable(on_achievement)? {
                let segment = call(transitions, c"segmentKey", &[a[2]])?;
                p.catch(|| on_achievement.call_plain(&[event, segment]))?;
            }
        }
    }
    Ok(emitted)
}
fn on_turn<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let completion = a[2];
    if !completion.truthy()? || !completion.get(c"resultDurable")?.is_true()? {
        return undef(p);
    }
    let Some(check) = p.catch(|| completion.get(c"isCurrentRunner"))? else {
        return undef(p);
    };
    let guard = if callable(check)? {
        let state = fields(p, &[("completion", completion), ("check", check)])?;
        function(state, "", 0, 0, |p, _| {
            p.get(c"check")?.call(p.get(c"completion")?, &[])
        })?
    } else {
        null(p)?
    };
    let turn = or(completion.get(c"turnId")?, null(p)?)?;
    let lineage = completion.get(c"lineage")?;
    let lineage = if lineage.truthy()? {
        lineage.get(c"kind")?
    } else {
        lineage
    };
    guarded(
        p,
        text(p, "turn.completed")?,
        a[0],
        fields(
            p,
            &[("turnId", turn), ("lineageKind", or(lineage, null(p)?)?)],
        )?,
        obj(p)?,
        guard,
    )?;
    undef(p)
}
fn subscribe<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    if !callable(a[0])? {
        return Err(p.type_error("listener must be a function"));
    }
    let subscribers = p.get(c"subscribers")?;
    call(subscribers, c"add", &[a[0]])?;
    function(
        fields(p, &[("subscribers", subscribers), ("listener", a[0])])?,
        "",
        0,
        0,
        |p, _| call(p.get(c"subscribers")?, c"delete", &[p.get(c"listener")?]),
    )
}
fn start<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    if p.get(c"started")?.truthy()? {
        return flag(p, false);
    }
    p.set(c"started", flag(p, true)?)?;
    call(
        p.get(c"bus")?,
        c"on",
        &[text(p, "task:state-changed")?, p.get(c"onStateChanged")?],
    )?;
    call(
        p.get(c"bus")?,
        c"on",
        &[text(p, "chat:turn-complete")?, p.get(c"onTurnComplete")?],
    )?;
    flag(p, true)
}
fn stop<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    if !p.get(c"started")?.truthy()? {
        return undef(p);
    }
    p.set(c"started", flag(p, false)?)?;
    call(
        p.get(c"bus")?,
        c"off",
        &[text(p, "task:state-changed")?, p.get(c"onStateChanged")?],
    )?;
    call(
        p.get(c"bus")?,
        c"off",
        &[text(p, "chat:turn-complete")?, p.get(c"onTurnComplete")?],
    )?;
    clear(p.get(c"subscribers")?)?;
    clear(p.get(c"goalMemory")?)?;
    undef(p)
}
fn forget<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    delete(p.get(c"goalMemory")?, a[0])?;
    undef(p)
}
fn recent<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let math = p.global()?.get(c"Math")?;
    let limit = call(
        math,
        c"max",
        &[
            num(p, 1.)?,
            call(
                math,
                c"min",
                &[with_default(a[0], num(p, 50.)?)?, num(p, 200.)?],
            )?,
        ],
    )?;
    slice(p.get(c"recent")?, -limit.number()?, None)
}

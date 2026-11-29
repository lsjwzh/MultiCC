//! A trigger defers only while isStreaming: once cleared, nothing is streaming.
//! Trigger runtime ownership: live definitions, durable manual fires and cleanup.
use super::{trigger_policy as policy, trigger_resources as resources, util::*};
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    let p = copy(p, &[("types", policy::types(p)?)])?;
    let out = methods(p, &[("createSessionTriggers", 1, |p, a| create(p, a[0]))])?;
    out.set(c"DEFAULT_TRIGGER_PROMPT", text(p, policy::PROMPT)?)?;
    out.set(c"TRIGGER_TYPES", p.get(c"types")?)?;
    Ok(out)
}
fn create<'a>(p: L<'a>, d: L<'a>) -> Result<L<'a>> {
    if !d.truthy()? || !object(d)? {
        return Err(p.type_error("trigger dependencies are required"));
    }
    for name in [
        "saveBestEffort",
        "cwdForSession",
        "appendEvent",
        "chatBroadcast",
    ] {
        if !callable(d.get_key(text(p, name)?)?)? {
            return Err(p.type_error(&format!("trigger dependency missing: {name}")));
        }
    }
    for (key, methods, name) in [
        (c"crypto", &[c"randomUUID"][..], "crypto.randomUUID"),
        (c"cron", &[c"validate", c"schedule"][..], "cron"),
        (c"chokidar", &[c"watch"][..], "chokidar.watch"),
        (c"fs", &[c"existsSync"][..], "fs.existsSync"),
        (c"path", &[c"relative"][..], "path"),
        (c"bus", &[c"on", c"emit"][..], "bus"),
    ] {
        let v = d.get(key)?;
        let mut valid = v.truthy()?;
        if valid {
            for method in methods {
                if !callable(v.get(method)?)? {
                    valid = false;
                    break;
                }
            }
        }
        if name == "path" && valid {
            valid = v.get(c"sep")?.truthy()?;
        }
        if !valid {
            return Err(p.type_error(&format!("trigger dependency missing: {name}")));
        }
    }
    if !d
        .get(c"persistedSessions")?
        .instance_of(p.global()?.get(c"Map")?)?
        || !d
            .get(c"chatSessions")?
            .instance_of(p.global()?.get(c"Map")?)?
    {
        return Err(p.type_error("trigger session Maps are required"));
    }
    if !d.get(c"sessionPersistence")?.truthy()?
        || !callable(d.get(c"sessionPersistence")?.get(c"mutate")?)?
    {
        return Err(p.type_error("trigger dependency missing: sessionPersistence.mutate"));
    }
    let timers = or(d.get(c"timers")?, obj(p)?)?;
    let p = fields(
        p,
        &[
            ("ports", root(p)?),
            ("types", p.get(c"types")?),
            ("deps", d),
            (
                "setTimeout",
                callable_default(timers.get(c"setTimeout")?, p.global()?.get(c"setTimeout")?)?,
            ),
            (
                "clearTimeout",
                callable_default(
                    timers.get(c"clearTimeout")?,
                    p.global()?.get(c"clearTimeout")?,
                )?,
            ),
            (
                "now",
                callable_default(d.get(c"now")?, p.global()?.get(c"Date")?.get(c"now")?)?,
            ),
            (
                "logger",
                or(d.get(c"logger")?, p.global()?.get(c"console")?)?,
            ),
            ("watchers", map(p)?),
            ("debouncers", map(p)?),
            ("cronTasks", map(p)?),
            ("deferred", map(p)?),
            ("closures", set(p)?),
            ("globCache", map(p)?),
            ("started", flag(p, false)?),
        ],
    )?;
    p.set(
        c"onTurnComplete",
        function(p, "onTurnComplete", 3, 3, |p, a| {
            let result = (|| {
                if callable(a[2].optional(c"isCurrentRunner")?)?
                    && !call(a[2], c"isCurrentRunner", &[])?.truthy()?
                {
                    return undef(p);
                }
                post_turn(p, a[0], a[1], a[2])?;
                undef(p)
            })();
            if let Err(e) = result {
                let e = caught_value(p, e)?;
                warn_error(
                    p,
                    "trigger_post_turn_failed",
                    fields(p, &[("sessionId", a[0])])?,
                    e,
                )?;
            }
            undef(p)
        })?,
    )?;
    freeze(defaulted_methods(
        p,
        &[
            ("start", 0, 0, start),
            ("stop", 0, 0, |p, _| async_result(p, || stop(p))),
            ("status", 0, 0, status),
            ("validateTrigger", 0, 1, |p, a| {
                policy::validate(p, default_object(a[0])?)
            }),
            ("triggerLabel", 1, 1, |_, a| policy::label(a[0])),
            ("globToRegex", 1, 1, |_, a| policy::glob(a[0])),
            ("matchGlob", 2, 2, |p, a| {
                policy::matches_glob(p, a[0], a[1])
            }),
            ("matchAnyGlob", 2, 2, |p, a| {
                flag(p, policy::any(p, a[0], a[1])?)
            }),
            ("fireTrigger", 3, 4, |p, a| {
                fire(p, a[0], a[1], a[2], default_object(a[3])?)
            }),
            ("firePostTurnTriggers", 3, 3, |p, a| {
                post_turn(p, a[0], a[1], a[2])
            }),
            ("reconcileSession", 1, 1, |p, a| reconcile(p, a[0])),
            ("reconcileAll", 0, 0, |p, _| reconcile_all(p)),
            ("teardownSession", 1, 1, |p, a| {
                resources::teardown(p, a[0])?;
                undef(p)
            }),
        ],
    )?)
}
pub(super) fn safe_error<'a>(p: L<'a>, error: L<'a>) -> Result<L<'a>> {
    call(
        root(p)?.get(c"publicSafety")?,
        c"sanitizePublicText",
        &[
            if error.truthy()? {
                error.get(c"message")?
            } else {
                error
            },
            text(p, "trigger runtime failed")?,
        ],
    )
}
pub(super) fn warn<'a>(p: L<'a>, event: &str, details: L<'a>) -> Result<()> {
    let details = spread(details)?;
    if details.get(c"error")?.truthy()? {
        details.set(
            c"error",
            safe_error(
                p,
                fields(p, &[("message", string(details.get(c"error")?)?)])?,
            )?,
        )?;
    }
    p.catch(|| {
        let logger = p.get(c"logger")?;
        if callable(logger.get(c"warn")?)? {
            call(logger, c"warn", &[text(p, event)?, details])?;
        }
        undef(p)
    })?;
    Ok(())
}
pub(super) fn warn_error<'a>(p: L<'a>, event: &str, details: L<'a>, e: L<'a>) -> Result<()> {
    details.set(c"error", safe_error(p, e)?)?;
    warn(p, event, details)
}
pub(super) fn background<'a>(p: L<'a>, id: L<'a>, t: L<'a>, reason: L<'a>) -> Result<L<'a>> {
    match fire(p, id, t, reason, obj(p)?) {
        Ok(v) => Ok(v),
        Err(e) => {
            let e = caught_value(p, e)?;
            warn_error(
                p,
                "trigger_background_fire_failed",
                fields(
                    p,
                    &[
                        ("sessionId", id),
                        ("triggerId", if t.truthy()? { t.get(c"id")? } else { t }),
                    ],
                )?,
                e,
            )?;
            flag(p, false)
        }
    }
}
fn fire<'a>(p: L<'a>, id: L<'a>, trigger: L<'a>, reason: L<'a>, opts: L<'a>) -> Result<L<'a>> {
    let d = p.get(c"deps")?;
    let persisted = get(d.get(c"persistedSessions")?, id)?;
    if !persisted.truthy()? || !trigger.truthy()? {
        return flag(p, false);
    }
    let candidates = or(persisted.get(c"triggers")?, array(p)?)?;
    let live = call(
        candidates,
        c"find",
        &[function(trigger, "", 1, 1, |t, a| {
            flag(t, a[0].get(c"id")?.equals(t.get(c"id")?)?)
        })?],
    )?;
    if !live.truthy()? {
        return flag(p, false);
    }
    let required = eq(opts.get(c"persistence")?, "required")?;
    let t = if required { trigger } else { live };
    if !t.get(c"enabled")?.truthy()? {
        return flag(p, false);
    }
    let at = now(p)?;
    let cooldown = or(t.get(c"cooldownMs")?, num(p, 0.)?)?;
    if cooldown.number()? > 0.
        && live.get(c"lastFiredAt")?.truthy()?
        && at.number()? - live.get(c"lastFiredAt")?.number()? < cooldown.number()?
    {
        return flag(p, false);
    }
    let chat = get(d.get(c"chatSessions")?, id)?;
    if chat.truthy()? && chat.get(c"isStreaming")?.truthy()? {
        let key = cat(p, &[id, text(p, ":")?, t.get(c"id")?])?;
        if !has(p.get(c"deferred")?, key)? {
            let state = fields(
                p,
                &[
                    ("owner", p),
                    ("id", id),
                    ("trigger", t),
                    ("reason", reason),
                    ("options", opts),
                    ("key", key),
                ],
            )?;
            let timer = p.get(c"setTimeout")?.call_plain(&[
                function(state, "", 0, 0, |s, _| {
                    let p = s.get(c"owner")?;
                    delete(p.get(c"deferred")?, s.get(c"key")?)?;
                    let result = fire(
                        p,
                        s.get(c"id")?,
                        s.get(c"trigger")?,
                        s.get(c"reason")?,
                        s.get(c"options")?,
                    );
                    if let Err(e) = result {
                        let e = caught_value(p, e)?;
                        warn_error(
                            p,
                            "trigger_deferred_fire_failed",
                            fields(
                                p,
                                &[
                                    ("sessionId", s.get(c"id")?),
                                    ("triggerId", s.get(c"trigger")?.get(c"id")?),
                                ],
                            )?,
                            e,
                        )?;
                    }
                    undef(p)
                })?,
                num(p, 6000.)?,
            ])?;
            put(p.get(c"deferred")?, key, timer)?;
        }
        return flag(p, false);
    }
    if required {
        let state = fields(p, &[("live", live), ("at", at)])?;
        call(
            d.get(c"sessionPersistence")?,
            c"mutate",
            &[
                text(p, "http.test-session-trigger")?,
                function(state, "", 0, 0, |s, _| {
                    s.get(c"live")?.assign(c"lastFiredAt", s.get(c"at")?)?;
                    undef(s)
                })?,
            ],
        )?;
    } else {
        live.assign(c"lastFiredAt", at)?;
        call(
            d,
            c"saveBestEffort",
            &[cat(
                p,
                &[
                    text(p, "runtime.trigger-fired.")?,
                    or(reason, text(p, "unknown")?)?,
                ],
            )?],
        )?;
    }
    let prompt = or(
        if t.get(c"prompt")?.truthy()? {
            call(t.get(c"prompt")?, c"trim", &[])?
        } else {
            t.get(c"prompt")?
        },
        text(p, policy::PROMPT)?,
    )?;
    call(
        d,
        c"appendEvent",
        &[
            persisted.get(c"dirId")?,
            text(p, "trigger_fired")?,
            cat(p, &[policy::label(t)?, text(p, " · ")?, reason])?,
            id,
        ],
    )?;
    call(
        d,
        c"chatBroadcast",
        &[
            id,
            fields(
                p,
                &[
                    ("type", text(p, "system")?),
                    ("subtype", text(p, "trigger_fired")?),
                    ("trigger", policy::label(t)?),
                    ("reason", reason),
                ],
            )?,
        ],
    )?;
    call(
        d.get(c"bus")?,
        c"emit",
        &[
            text(p, "chat:run")?,
            id,
            prompt,
            fields(p, &[("originTrigger", flag(p, true)?)])?,
        ],
    )?;
    flag(p, true)
}
fn post_turn<'a>(p: L<'a>, id: L<'a>, _chat: L<'a>, completion: L<'a>) -> Result<L<'a>> {
    if !completion.truthy()? || !completion.get(c"resultDurable")?.is_true()? {
        return num(p, 0.);
    }
    if completion.get(c"lineage")?.truthy()?
        && eq(completion.get(c"lineage")?.get(c"kind")?, "trigger")?
    {
        return num(p, 0.);
    }
    let persisted = get(p.get(c"deps")?.get(c"persistedSessions")?, id)?;
    if !persisted.truthy()? || !persisted.get(c"triggers")?.is_array()? {
        return num(p, 0.);
    }
    let ts = persisted.get(c"triggers")?;
    let mut count = 0.;
    let mut i = 0;
    while i < length(ts)? {
        let t = ts.element(i)?;
        if t.get(c"enabled")?.truthy()?
            && eq(t.get(c"type")?, "post-turn")?
            && fire(p, id, t, text(p, "post-turn")?, obj(p)?)?.truthy()?
        {
            count += 1.;
        }
        i += 1;
    }
    num(p, count)
}
fn reconcile<'a>(p: L<'a>, id: L<'a>) -> Result<L<'a>> {
    resources::teardown(p, id)?;
    if !p.get(c"started")?.truthy()? {
        return flag(p, false);
    }
    let persisted = get(p.get(c"deps")?.get(c"persistedSessions")?, id)?;
    if !persisted.truthy()? {
        return flag(p, false);
    }
    resources::build_watcher(p, id, persisted)?;
    resources::build_cron(p, id, persisted)?;
    flag(p, true)
}
fn reconcile_all(p: L<'_>) -> Result<L<'_>> {
    let iterator = call(p.get(c"deps")?.get(c"persistedSessions")?, c"entries", &[])?;
    let mut count = 0.;
    loop {
        let next = call(iterator, c"next", &[])?;
        if next.get(c"done")?.truthy()? {
            break;
        }
        let pair = next.get(c"value")?;
        let ts = pair.element(1)?.get(c"triggers")?;
        if !ts.is_array()? || length(ts)? == 0 {
            continue;
        }
        reconcile(p, pair.element(0)?)?;
        count += 1.;
    }
    if count > 0. && callable(p.get(c"logger")?.get(c"info")?)? {
        p.catch(|| {
            call(
                p.get(c"logger")?,
                c"info",
                &[
                    text(p, "triggers_armed")?,
                    fields(p, &[("sessions", num(p, count)?)])?,
                ],
            )
        })?;
    }
    num(p, count)
}
fn start<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    if p.get(c"started")?.truthy()? {
        return flag(p, false);
    }
    p.set(c"started", flag(p, true)?)?;
    call(
        p.get(c"deps")?.get(c"bus")?,
        c"on",
        &[text(p, "chat:turn-complete")?, p.get(c"onTurnComplete")?],
    )?;
    reconcile_all(p)?;
    flag(p, true)
}
fn stop(p: L<'_>) -> Result<L<'_>> {
    if p.get(c"started")?.truthy()? {
        let bus = p.get(c"deps")?.get(c"bus")?;
        if callable(bus.get(c"off")?)? {
            call(
                bus,
                c"off",
                &[text(p, "chat:turn-complete")?, p.get(c"onTurnComplete")?],
            )?;
        } else if callable(bus.get(c"removeListener")?)? {
            call(
                bus,
                c"removeListener",
                &[text(p, "chat:turn-complete")?, p.get(c"onTurnComplete")?],
            )?;
        }
        p.set(c"started", flag(p, false)?)?;
    }
    let ids = set(p)?;
    for key in [c"watchers", c"cronTasks", c"debouncers", c"deferred"] {
        let entries = list(call(p.get(key)?, c"keys", &[])?)?;
        for i in 0..length(entries)? {
            let v = entries.element(i)?;
            let v = if key == c"deferred" {
                call(v, c"split", &[text(p, ":")?])?.element(0)?
            } else {
                v
            };
            call(ids, c"add", &[v])?;
        }
    }
    let ids = list(ids)?;
    for i in 0..length(ids)? {
        resources::teardown(p, ids.element(i)?)?;
    }
    if size(p.get(c"closures")?)? > 0. {
        return then(
            call(
                p.global()?.get(c"Promise")?,
                c"allSettled",
                &[list(p.get(c"closures")?)?],
            )?,
            p,
            noop,
        );
    }
    undef(p)
}
fn status<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let mut crons = 0.;
    let mut debouncers = 0.;
    for (key, field, total) in [
        (c"cronTasks", c"length", &mut crons),
        (c"debouncers", c"size", &mut debouncers),
    ] {
        let vs = list(call(p.get(key)?, c"values", &[])?)?;
        for i in 0..length(vs)? {
            *total += vs.element(i)?.get(field)?.number()?;
        }
    }
    freeze(fields(
        p,
        &[
            ("started", p.get(c"started")?),
            ("watchers", p.get(c"watchers")?.get(c"size")?),
            ("cronTasks", num(p, crons)?),
            ("debouncers", num(p, debouncers)?),
            ("deferred", p.get(c"deferred")?.get(c"size")?),
            ("pendingClosures", p.get(c"closures")?.get(c"size")?),
        ],
    )?)
}

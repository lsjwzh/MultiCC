//! Chokidar/cron are host handles; Rust owns callback policy and every teardown.
use super::{trigger_policy as policy, triggers as t, util::*};
fn failure<'a>(p: L<'a>, event: &str, id: L<'a>, e: napi::Error) -> Result<()> {
    let e = caught_value(p, e)?;
    t::warn_error(p, event, fields(p, &[("sessionId", id)])?, e)
}
pub(super) fn build_watcher<'a>(p: L<'a>, id: L<'a>, persisted: L<'a>) -> Result<()> {
    let d = p.get(c"deps")?;
    let triggers = call(
        or(persisted.get(c"triggers")?, array(p)?)?,
        c"filter",
        &[function(p, "", 1, 1, |p, a| {
            flag(
                p,
                a[0].get(c"enabled")?.truthy()? && eq(a[0].get(c"type")?, "file-change")?,
            )
        })?],
    )?;
    if length(triggers)? == 0 {
        return Ok(());
    }
    let directory = (|| {
        let path = if persisted.get(c"worktreePath")?.truthy()? {
            persisted.get(c"worktreePath")?
        } else {
            call(d, c"cwdForSession", &[persisted])?
        };
        if !path.truthy()? || !call(d.get(c"fs")?, c"existsSync", &[path])?.truthy()? {
            null(p)
        } else {
            Ok(path)
        }
    })();
    let directory = match directory {
        Ok(v) => v,
        Err(e) => {
            failure(p, "trigger_watch_root_failed", id, e)?;
            return Ok(());
        }
    };
    if !directory.truthy()? {
        return Ok(());
    }
    let watcher = (|| {
        call(
            d.get(c"chokidar")?,
            c"watch",
            &[
                directory,
                fields(
                    p,
                    &[
                        ("ignoreInitial", flag(p, true)?),
                        ("persistent", flag(p, true)?),
                        ("depth", num(p, 20.)?),
                        (
                            "ignored",
                            function(p, "", 1, 1, |p, a| {
                                call(
                                    regex(
                                        p,
                                        r"(^|[/\\])(\.git|node_modules|\.multicc-worktrees|\.DS_Store)([/\\]|$)",
                                        "",
                                    )?,
                                    c"test",
                                    &[a[0]],
                                )
                            })?,
                        ),
                    ],
                )?,
            ],
        )
    })();
    let watcher = match watcher {
        Ok(v) => v,
        Err(e) => {
            failure(p, "trigger_watch_failed", id, e)?;
            return Ok(());
        }
    };
    let debouncers = map(p)?;
    put(p.get(c"debouncers")?, id, debouncers)?;
    let state = fields(
        p,
        &[
            ("owner", p),
            ("id", id),
            ("directory", directory),
            ("triggers", triggers),
            ("debouncers", debouncers),
        ],
    )?;
    let on_change = function(state, "onChange", 1, 1, |s, a| {
        let p = s.get(c"owner")?;
        let path = p.get(c"deps")?.get(c"path")?;
        let id = s.get(c"id")?;
        let relative = (|| {
            join(
                call(
                    call(path, c"relative", &[s.get(c"directory")?, a[0]])?,
                    c"split",
                    &[path.get(c"sep")?],
                )?,
                "/",
            )
        })();
        let relative = match relative {
            Ok(v) => v,
            Err(e) => {
                failure(p, "trigger_watch_event_failed", id, e)?;
                return undef(p);
            }
        };
        let triggers = s.get(c"triggers")?;
        let debouncers = s.get(c"debouncers")?;
        for i in 0..length(triggers)? {
            let trigger = triggers.element(i)?;
            if !policy::any(p, relative, trigger.get(c"paths")?)? {
                continue;
            }
            if has(debouncers, trigger.get(c"id")?)? {
                p.get(c"clearTimeout")?
                    .call_plain(&[get(debouncers, trigger.get(c"id")?)?])?;
            }
            let state = copy(s, &[("trigger", trigger), ("relative", relative)])?;
            let timer = p.get(c"setTimeout")?.call_plain(&[
                function(state, "", 0, 0, |s, _| {
                    let p = s.get(c"owner")?;
                    let trigger = s.get(c"trigger")?;
                    delete(s.get(c"debouncers")?, trigger.get(c"id")?)?;
                    t::background(
                        p,
                        s.get(c"id")?,
                        trigger,
                        cat(p, &[text(p, "file:")?, s.get(c"relative")?])?,
                    )?;
                    undef(p)
                })?,
                or(trigger.get(c"debounceMs")?, num(p, 3000.)?)?,
            ])?;
            put(debouncers, trigger.get(c"id")?, timer)?;
        }
        undef(p)
    })?;
    let emitter = call(watcher, c"on", &[text(p, "add")?, on_change])?;
    let emitter = call(emitter, c"on", &[text(p, "change")?, on_change])?;
    call(emitter, c"on", &[text(p, "unlink")?, on_change])?;
    call(
        watcher,
        c"on",
        &[
            text(p, "error")?,
            function(state, "", 1, 1, |s, a| {
                let p = s.get(c"owner")?;
                t::warn_error(
                    p,
                    "trigger_watch_error",
                    fields(p, &[("sessionId", s.get(c"id")?)])?,
                    a[0],
                )?;
                undef(p)
            })?,
        ],
    )?;
    put(p.get(c"watchers")?, id, watcher)?;
    Ok(())
}
pub(super) fn build_cron<'a>(p: L<'a>, id: L<'a>, persisted: L<'a>) -> Result<()> {
    let triggers = call(
        or(persisted.get(c"triggers")?, array(p)?)?,
        c"filter",
        &[function(p, "", 1, 1, |p, a| {
            flag(
                p,
                a[0].get(c"enabled")?.truthy()?
                    && eq(a[0].get(c"type")?, "schedule")?
                    && a[0].get(c"cron")?.truthy()?,
            )
        })?],
    )?;
    let tasks = array(p)?;
    let cron = p.get(c"deps")?.get(c"cron")?;
    for i in 0..length(triggers)? {
        let trigger = triggers.element(i)?;
        if !call(cron, c"validate", &[trigger.get(c"cron")?])?.truthy()? {
            continue;
        }
        let result = (|| {
            let state = fields(p, &[("owner", p), ("id", id), ("trigger", trigger)])?;
            push(
                tasks,
                call(
                    cron,
                    c"schedule",
                    &[
                        trigger.get(c"cron")?,
                        function(state, "", 0, 0, |s, _| {
                            t::background(
                                s.get(c"owner")?,
                                s.get(c"id")?,
                                s.get(c"trigger")?,
                                text(s, "schedule")?,
                            )?;
                            undef(s)
                        })?,
                    ],
                )?,
            )?;
            undef(p)
        })();
        if let Err(e) = result {
            let e = caught_value(p, e)?;
            t::warn_error(
                p,
                "trigger_cron_failed",
                fields(p, &[("sessionId", id), ("cron", trigger.get(c"cron")?)])?,
                e,
            )?;
        }
    }
    if length(tasks)? > 0 {
        put(p.get(c"cronTasks")?, id, tasks)?;
    }
    Ok(())
}
fn remember<'a>(p: L<'a>, v: L<'a>) -> Result<()> {
    if !v.truthy()? || !callable(v.get(c"then")?)? {
        return Ok(());
    }
    let closure = recover(v, p, |p, a| {
        t::warn_error(p, "trigger_watcher_close_failed", obj(p)?, a[0])?;
        undef(p)
    })?;
    let state = fields(p, &[("owner", p)])?;
    let closure = finally(closure, state, |s, _| {
        flag(
            s,
            delete(s.get(c"owner")?.get(c"closures")?, s.get(c"closure")?)?,
        )
    })?;
    state.set(c"closure", closure)?;
    call(p.get(c"closures")?, c"add", &[closure])?;
    Ok(())
}
pub(super) fn teardown<'a>(p: L<'a>, id: L<'a>) -> Result<()> {
    let prefix = cat(p, &[id, text(p, ":")?])?;
    let entries = list(p.get(c"deferred")?)?;
    for i in 0..length(entries)? {
        let pair = entries.element(i)?;
        if call(pair.element(0)?, c"startsWith", &[prefix])?.truthy()? {
            p.get(c"clearTimeout")?.call_plain(&[pair.element(1)?])?;
            delete(p.get(c"deferred")?, pair.element(0)?)?;
        }
    }
    let timers = get(p.get(c"debouncers")?, id)?;
    if timers.truthy()? {
        let vs = list(call(timers, c"values", &[])?)?;
        for i in 0..length(vs)? {
            p.get(c"clearTimeout")?.call_plain(&[vs.element(i)?])?;
        }
        clear(timers)?;
        delete(p.get(c"debouncers")?, id)?;
    }
    let watcher = get(p.get(c"watchers")?, id)?;
    if watcher.truthy()? {
        delete(p.get(c"watchers")?, id)?;
        let result = (|| {
            if callable(watcher.get(c"removeAllListeners")?)? {
                call(watcher, c"removeAllListeners", &[])?;
            }
            if callable(watcher.get(c"close")?)? {
                remember(p, call(watcher, c"close", &[])?)?;
            }
            undef(p)
        })();
        if let Err(e) = result {
            failure(p, "trigger_watcher_close_failed", id, e)?;
        }
    }
    let tasks = get(p.get(c"cronTasks")?, id)?;
    if tasks.truthy()? {
        for i in 0..length(tasks)? {
            let task = tasks.element(i)?;
            let result = (|| {
                if task.truthy()? && callable(task.get(c"stop")?)? {
                    call(task, c"stop", &[])?;
                }
                undef(p)
            })();
            if let Err(e) = result {
                failure(p, "trigger_cron_stop_failed", id, e)?;
            }
        }
        delete(p.get(c"cronTasks")?, id)?;
    }
    Ok(())
}

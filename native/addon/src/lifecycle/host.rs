//! Lifecycle composition for the live host. Runtime work begins in registered
//! coordinator callbacks, including the history and orchestration accessors.
use super::*;

pub(super) fn runtime<'a>(s: L<'a>, key: &CStr) -> Result<L<'a>> {
    s.get(c"deps")?.get(key)
}
pub(super) fn invoke<'a>(s: L<'a>, key: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    runtime(s, key)?.call_plain(args)
}

fn checkpoint<'a>(s: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let flush = async_result(s, || partial::flush(s, undef(s)?))?;
    let flush = recover(flush, s, |s, a| {
        report(
            s.get(c"log")?,
            c"error",
            &format!("[multicc] shutdown flush error: {}", error_message(a[0])?),
        )
    })?;
    then(flush, s, |s, _| {
        invoke(
            s,
            c"savePersistedSessionsBestEffort",
            &[text(s, "teardown.checkpoint")?],
        )?;
        undef(s)
    })
}
fn final_flush<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let flush = async_result(s, || partial::flush(s, a[0]))?;
    let flush = then(flush, s, |s, a| {
        if a[0].truthy()? {
            report(
                s.get(c"log")?,
                c"log",
                &format!(
                    "[multicc] shutdown flushed {} partial message(s) after drain",
                    fold_string(a[0])?
                ),
            )?;
        }
        undef(s)
    })?;
    recover(flush, s, |s, a| {
        report(
            s.get(c"log")?,
            c"error",
            &format!("[multicc] post-drain flush error: {}", error_message(a[0])?),
        )
    })
}
fn stop_best_effort<'a>(s: L<'a>, key: &CStr) -> Result<L<'a>> {
    let work = async_result(s, || call(runtime(s, key)?, c"stop", &[]))?;
    recover(work, s, noop)
}
fn quiesce<'a>(s: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    invoke(s, c"setServiceReady", &[flag(s, false)?])?;
    for key in [c"waitInjector", c"cronTasks", c"tunnel"] {
        s.catch(|| call(runtime(s, key)?, c"stop", &[]))?;
    }
    let work = stop_best_effort(s, c"skillSyncRuntime")?;
    let work = then(work, s, |s, _| stop_best_effort(s, c"triggerRuntime"))?;
    let work = then(work, s, |s, _| {
        stop_best_effort(s, c"sessionHibernationRuntime")
    })?;
    let work = then(work, s, |s, _| {
        s.catch(|| call(runtime(s, c"pushRuntime")?, c"stop", &[]))?;
        stop_best_effort(s, c"lanDiscovery")
    })?;
    then(work, s, |s, _| {
        let history = invoke(s, c"getChatHistoryRuntime", &[])?;
        if history.truthy()? {
            s.catch(|| call(history, c"stop", &[]))?;
        }
        let timers = s.get(c"timers")?;
        timers.for_each(|handle| {
            timer(s, c"clearTimeout", &[handle])?;
            timer(s, c"clearInterval", &[handle])?;
            Ok(())
        })?;
        call(timers, c"clear", &[])
    })
}
fn in_flight<'a>(s: L<'a>, name: L<'a>, cs: L<'a>) -> Result<bool> {
    if !cs.truthy()? {
        return Ok(false);
    }
    if cs.get(c"claudeProc")?.truthy()? {
        return Ok(true);
    }
    if !invoke(s, c"isResidentSession", &[cs.get(c"cli")?, cs])?.truthy()? {
        return Ok(false);
    }
    call(runtime(s, c"chatStream")?, c"status", &[name])?
        .optional(c"busy")?
        .truthy()
}
fn aux_busy(s: L<'_>) -> Result<bool> {
    let aux = runtime(s, c"auxQueue")?;
    Ok(aux.get(c"processing")?.truthy()? || aux.get(c"queue")?.get(c"length")?.truthy()?)
}
fn drain<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let chats = runtime(s, c"chatSessions")?;
    let draining = s.global()?.get(c"Set")?.construct(&[])?;
    chats.for_each(|entry| {
        let (name, cs) = entry.iterator_pair()?;
        if in_flight(s, name, cs)? {
            call(draining, c"add", &[name])?;
        }
        Ok(())
    })?;
    let count = draining.get(c"size")?.number()?;
    if count == 0. && !aux_busy(s)? {
        return undef(s);
    }
    let suffix = if aux_busy(s)? { " + aux queue" } else { "" };
    let grace = a[0].get(c"graceMs")?;
    report(
        s.get(c"log")?,
        c"log",
        &format!(
            "[multicc] shutdown → draining {count} chat turn(s){suffix} (grace {}ms)",
            fold_string(grace)?
        ),
    )?;
    let f = fields(
        s,
        &[
            ("s", s),
            ("draining", draining),
            ("chats", chats),
            ("start", num(s, date_now(s)?)?),
            ("grace", grace),
        ],
    )?;
    let executor = function(f, "", 2, 2, |f, a| {
        f.set(c"resolve", a[0])?;
        let poll = function(f, "", 0, 0, |f, _| {
            let s = f.get(c"s")?;
            let draining = f.get(c"draining")?;
            let names = call(s.global()?.get(c"Array")?, c"from", &[draining])?;
            names.for_each(|name| {
                let cs = call(f.get(c"chats")?, c"get", &[name])?;
                if !in_flight(s, name, cs)? {
                    call(draining, c"delete", &[name])?;
                }
                Ok(())
            })?;
            if (!draining.get(c"size")?.truthy()? && !aux_busy(s)?)
                || date_now(s)? - f.get(c"start")?.number()? > f.get(c"grace")?.number()?
            {
                timer(s, c"clearInterval", &[f.get(c"timer")?])?;
                f.get(c"resolve")?.call_plain(&[])?;
            }
            undef(s)
        })?;
        f.set(c"timer", timer(f, c"setInterval", &[poll, num(f, 300.)?])?)?;
        undef(f)
    })?;
    s.global()?.get(c"Promise")?.construct(&[executor])
}
fn graceful<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    if invoke(s, c"getShuttingDown", &[])?.truthy()? {
        return undef(s);
    }
    invoke(s, c"setShuttingDown", &[flag(s, true)?])?;
    let opts = fields(
        s,
        &[
            ("reason", a[0]),
            ("graceMs", num(s, 60000.)?),
            ("exitCode", num(s, 0.)?),
        ],
    )?;
    let work = call(s.get(c"coordinator")?, c"shutdown", &[opts])?;
    recover(work, s, |s, a| {
        report(
            s.get(c"log")?,
            c"error",
            &format!("[multicc] shutdown driver error: {}", error_message(a[0])?),
        )?;
        call(s.get(c"process")?, c"exit", &[num(s, 1.)?])
    })?;
    undef(s)
}
pub(super) fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let d = a[0];
    if !callable(d.optional(c"isResidentSession")?)? {
        return Err(d.type_error("[host-lifecycle] isResidentSession port is required"));
    }
    if !callable(d.get(c"finishProviderAttempt")?)? {
        return Err(d.type_error("[host-lifecycle] finishProviderAttempt is required"));
    }
    if !callable(d.get(c"replay")?.optional(c"clearClients")?)? {
        return Err(d.type_error("[host-lifecycle] replay hub is required"));
    }
    let g = p.global()?;
    let log = with_default(d.get(c"log")?, g.get(c"console")?)?;
    let proc = with_default(d.get(c"process")?, g.get(c"process")?)?;
    let global = with_default(d.get(c"global")?, g)?;
    let captured = pick(
        d,
        &[
            c"isResidentSession",
            c"getShuttingDown",
            c"setShuttingDown",
            c"setServiceReady",
            c"getChatHistoryRuntime",
            c"getOrchestrationRuntime",
            c"chatSessions",
            c"sessions",
            c"auxQueue",
            c"appendChatMessage",
            c"isCurrentTurnRunner",
            c"recordPartialCheckpoint",
            c"assistantCheckpointKey",
            c"savePersistedSessionsBestEffort",
            c"waitInjector",
            c"cronTasks",
            c"tunnel",
            c"skillSyncRuntime",
            c"triggerRuntime",
            c"pushRuntime",
            c"lanDiscovery",
            c"wechatBridge",
            c"feishuBridge",
            c"telegramBridge",
            c"discordBridge",
            c"slackBridge",
            c"wss",
            c"server",
            c"turnProgressHeartbeat",
            c"backgroundTaskRuntime",
            c"cancelClassify",
            c"assignKillReason",
            c"finishProviderAttempt",
            c"chatStream",
            c"cleanupPushMonitor",
            c"stopOutputCapture",
            c"routerToolHost",
            c"sessionPersistence",
            c"qwenAudioSupervisor",
            c"sessionHibernationRuntime",
            c"replay",
        ],
    )?;
    let cap = d
        .get(c"chatFlushTimeoutMs")?
        .number_value()?
        .filter(|v| v.is_finite())
        .unwrap_or(10000.);
    let coordinator = shutdown::coordinator(fields(p, &[("logger", log), ("process", proc)])?)?;
    let timers = g.get(c"Set")?.construct(&[])?;
    let s = fields(
        p,
        &[
            ("deps", captured),
            ("log", log),
            ("process", proc),
            ("partialCap", num(p, cap)?),
            ("timers", timers),
            ("coordinator", coordinator),
        ],
    )?;
    let getter = function(coordinator, "", 0, 0, |c, _| {
        call(c, c"isShuttingDown", &[])
    })?;
    call(
        g.get(c"Object")?,
        c"defineProperty",
        &[
            global,
            text(s, "_shuttingDownCoordinated")?,
            fields(s, &[("get", getter)])?,
        ],
    )?;
    let hooks: &[(&CStr, usize, Action)] = &[
        (c"onCheckpoint", 0, checkpoint),
        (c"onCheckpoint", 0, quiesce),
        (c"onDrain", 1, drain),
        (c"onFinalFlush", 1, final_flush),
        (c"onClose", 0, close::http),
        (c"onClose", 0, close::bridges),
        (c"onClose", 0, |s, _| {
            let audio = runtime(s, c"qwenAudioSupervisor")?;
            if audio.optional(c"stopAll")?.nullish()? {
                return undef(s);
            }
            call(audio, c"stopAll", &[])
        }),
        (c"onClose", 0, close::websockets),
        (c"onClose", 0, close::sessions),
        (c"onClose", 0, close::orchestration),
        (c"onClose", 0, |s, _| {
            call(runtime(s, c"sessionPersistence")?, c"stop", &[])
        }),
    ];
    for &(key, n, run) in hooks {
        call(coordinator, key, &[function(s, "", n, n, run)?])?;
    }
    for sig in ["SIGINT", "SIGTERM"] {
        let v = text(s, sig)?;
        let handler = function(s, "", 0, 0, move |s, _| graceful(s, &mut [text(s, sig)?]))?;
        call(proc, c"on", &[v, handler])?;
    }
    let api = methods(
        s,
        &[
            ("gracefulShutdown", 1, graceful),
            ("trackServiceTimer", 1, |s, a| {
                let t = a[0];
                if t.truthy()? {
                    call(s.get(c"timers")?, c"add", &[t])?;
                    if callable(t.get(c"unref")?)? {
                        call(t, c"unref", &[])?;
                    }
                }
                Ok(t)
            }),
        ],
    )?;
    api.set(c"shutdownCoordinator", coordinator)?;
    Ok(api)
}

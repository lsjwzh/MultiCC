//! Runtime composition and event-loop continuations. No JS policy facade remains.
use super::*;
use crate::host_methods::{arg, default_object, env as environment, raw};

fn positive(v: L<'_>, fallback: f64) -> Result<L<'_>> {
    num(
        v,
        match v.number_value()? {
            Some(n) if n.is_finite() && n.fract() == 0. && n > 0. && n <= 9007199254740991. => n,
            _ => fallback,
        },
    )
}
fn finite(v: L<'_>) -> Result<Option<f64>> {
    Ok(v.number_value()?.filter(|n| n.is_finite()))
}
fn chosen<'a>(v: L<'a>, fallback: L<'a>) -> Result<L<'a>> {
    Ok(if callable(v)? { v } else { fallback })
}
fn create<'a>(base: L<'a>, d: L<'a>) -> Result<L<'a>> {
    let n = base.get(c"native")?;
    let d = raw(d, service::history_assert_deps(environment(d), arg(d)?)?);
    let now = chosen(d.get(c"now")?, d.global()?.get(c"Date")?.get(c"now")?)?;
    let page = positive(d.get(c"historyPageSize")?, 5.)?;
    let p = fields(base, &[("deps", d), ("now", now), ("pageSize", page)])?;
    let options = fields(d, &[])?;
    for key in [
        c"history",
        c"idFactory",
        c"canDeleteSession",
        c"isMessageProtected",
        c"referencingTasks",
        c"cacheMaxEntries",
        c"cacheMaxBytes",
    ] {
        options.set(key, d.get(key)?)?;
    }
    options.set(c"clock", now)?;
    options.set(c"maxMessages", positive(d.get(c"maxMessages")?, 10000.)?)?;
    options.set(
        c"retentionPolicy",
        chosen(d.get(c"retentionPolicy")?, null(d)?)?,
    )?;
    for (key, op, count) in [
        (c"postPersist", "handleCommittedHistoryEvent", 1),
        (c"onPostPersistError", "postPersistError", 2),
    ] {
        options.set(
            key,
            function(p, "", count, count, move |p, a| run(p, op, a))?,
        )?;
    }
    options.set(
        c"isSessionPinned",
        function(p, "", 1, 1, |p, a| {
            if !p.get(c"runtime")?.truthy()? {
                return flag(p, false);
            }
            run(p, "isSessionPinned", a)
        })?,
    )?;
    let owned = call(
        base.get(c"serviceApi")?,
        c"createChatHistoryServiceWithOwner",
        &[options],
    )?;
    let ports = fields(p, &[])?;
    for key in [
        c"history",
        c"sessionDeletionFacts",
        c"chatSessions",
        c"idFactory",
        c"chatBroadcast",
        c"distillHistoryIntoMemory",
        c"maybeSchedulePeriodicMemoryReview",
        c"auxSessionId",
        c"maxMessages",
        c"maxBytes",
    ] {
        ports.set(key, d.get(key)?)?;
    }
    ports.set(c"service", owned.get(c"owner")?)?;
    ports.set(c"serviceAnchor", owned.get(c"anchor")?)?;
    ports.set(c"clock", now)?;
    for key in [c"taskShortCode", c"projectMessages", c"retentionPolicy"] {
        ports.set(key, chosen(d.get(key)?, null(d)?)?)?;
    }
    ports.set(c"historyPageSize", page)?;
    ports.set(
        c"memoryDistillBatch",
        positive(d.get(c"memoryDistillBatch")?, 10.)?,
    )?;
    ports.set(
        c"incrementalSaveDelayMs",
        num(
            d,
            finite(d.get(c"incrementalSaveDelayMs")?)?
                .filter(|n| *n >= 0.)
                .unwrap_or(5000.),
        )?,
    )?;
    let logger = d.get(c"logger")?;
    ports.set(
        c"logger",
        if logger.truthy()? {
            logger
        } else {
            d.global()?.get(c"console")?
        },
    )?;
    ports.set(c"sanitizePublicText", base.get(c"sanitizePublicText")?)?;
    for key in [c"setImmediate", c"setTimeout", c"clearTimeout"] {
        ports.set(key, chosen(d.get(key)?, base.get(key)?)?)?;
    }
    ports.set(
        c"runIncrementalSave",
        function(p, "runIncrementalSave", 4, 4, |p, a| {
            if run(p, "incrementalSaveTick", a)?.truthy()? {
                drive(p, string(a[0])?)?;
            }
            undefined(p)
        })?,
    )?;
    for (key, op, count) in [
        (c"runPeriodicReview", "runPeriodicReview", 1),
        (c"runDistillFailure", "distillFailed", 2),
        (c"afterCommitTick", "lastActivityCommit", 2),
    ] {
        ports.set(
            key,
            function(p, "", count, count, move |p, a| run(p, op, a))?,
        )?;
    }
    let anchor = fields(p, &[("ports", ports)])?;
    p.set(c"anchor", anchor)?;
    p.set(
        c"runtime",
        n.get(c"RustChatHistoryRuntime")?.construct(&[anchor])?,
    )?;
    p.set(c"service", owned.get(c"service")?)?;
    p.set(c"drive", function(p, "drive", 1, 1, |p, a| drive(p, a[0]))?)?;
    p.set(c"replay", base.get(c"replay")?)?;
    p.set(c"defaultCheckpoint", base.get(c"defaultCheckpoint")?)?;
    p.set(
        c"randomBytes",
        chosen(d.get(c"randomBytes")?, base.get(c"randomBytes")?)?,
    )?;
    p.set(c"pruning", base.get(c"pruning")?)?;
    let reader = fields(
        p,
        &[("deps", d), ("createReader", base.get(c"createReader")?)],
    )?;
    p.set(
        c"readOpencode",
        function(reader, "readOpencode", 2, 2, |r, a| {
            let mut reader = r.get(c"reader")?;
            if !reader.truthy()? {
                let d = r.get(c"deps")?;
                reader = d.get(c"opencodeContextReader")?;
                if !reader.truthy()? {
                    reader = r
                        .get(c"createReader")?
                        .call_plain(&[fields(r, &[("logger", d.get(c"logger")?)])?])?;
                }
                r.set(c"reader", reader)?;
            }
            call(reader, c"read", a)
        })?,
    )?;
    p.set(c"host", raw(p, history_host_api(environment(p), arg(p)?)?))?;
    p.set(c"drivers", p.global()?.get(c"Map")?.construct(&[])?)?;
    facade(p)
}

// Register before advance: storage and broadcast ports may synchronously reenter.
fn drive<'a>(p: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let drivers = p.get(c"drivers")?;
    if call(drivers, c"has", &[id])?.truthy()? {
        return call(drivers, c"get", &[id]);
    }
    let deferred = call(p.global()?.get(c"Promise")?, c"withResolvers", &[])?;
    let promise = deferred.get(c"promise")?;
    call(drivers, c"set", &[id, promise])?;
    let f = fields(p, &[("ports", p), ("id", id), ("deferred", deferred)])?;
    pump(f)?;
    call(
        promise,
        c"catch",
        &[function(p, "", 0, 0, |p, _| undefined(p))?],
    )?;
    Ok(promise)
}
fn finish<'a>(f: L<'a>, error: Option<L<'a>>) -> Result<L<'a>> {
    let p = f.get(c"ports")?;
    let id = f.get(c"id")?;
    let outcome = match error {
        Some(e) => {
            let reason = match call(p.get(c"host")?, c"failWaiters", &[id, e]) {
                Ok(_) => e,
                Err(err) => caught(f, err)?,
            };
            call(f.get(c"deferred")?, c"reject", &[reason])
        }
        None => call(f.get(c"deferred")?, c"resolve", &[]),
    };
    call(p.get(c"drivers")?, c"delete", &[id])?;
    outcome?;
    undefined(f)
}
fn pump(f: L<'_>) -> Result<L<'_>> {
    let result = (|| {
        let io = call(f.get(c"ports")?.get(c"host")?, c"advance", &[f.get(c"id")?])?;
        if !io.truthy()? {
            return finish(f, None);
        }
        let wait = call(f.global()?.get(c"Promise")?, c"resolve", &[io])?;
        call(
            wait,
            c"then",
            &[
                continuation(f, |f, _| pump(f))?,
                continuation(f, |f, e| finish(f, Some(e)))?,
            ],
        )?;
        undefined(f)
    })();
    match result {
        Ok(v) => Ok(v),
        Err(e) => finish(f, Some(caught(f, e)?)),
    }
}
fn wall(p: L<'_>) -> Result<f64> {
    call(p.global()?.get(c"Date")?, c"now", &[])?.number()
}
fn settle<'a>(p: L<'a>, options: L<'a>) -> Result<L<'a>> {
    async_result(p, || {
        let options = default_object(options)?;
        let deadline = match finite(options.get(c"deadline")?)? {
            Some(n) => n,
            None => {
                wall(p)?
                    + finite(options.get(c"timeoutMs")?)?
                        .filter(|n| *n >= 0.)
                        .unwrap_or(60000.)
            }
        };
        settle_tick(fields(p, &[("ports", p), ("deadline", num(p, deadline)?)])?)
    })
}
fn settle_tick(f: L<'_>) -> Result<L<'_>> {
    let p = f.get(c"ports")?;
    let pending = run(p, "pendingMutationSessions", &[])?;
    if pending.truthy()? {
        pending.for_each(|id| {
            drive(p, string(id)?)?;
            Ok(())
        })?;
    }
    let drivers = p.get(c"drivers")?;
    let active = drivers.get(c"size")?.truthy()?;
    if !active && !run(p, "hasPendingMutations", &[])?.truthy()? {
        return flag(f, true);
    }
    let remaining = f.get(c"deadline")?.number()? - wall(p)?;
    if !(remaining > 0.) {
        return flag(f, false);
    }
    let promise = f.global()?.get(c"Promise")?;
    if !active {
        let pause = call(promise, c"withResolvers", &[])?;
        f.global()?
            .get(c"setTimeout")?
            .call_plain(&[pause.get(c"resolve")?, num(f, remaining.min(10.))?])?;
        return then(f, pause.get(c"promise")?, |f, _| settle_tick(f));
    }
    // Capture the current drivers before entering the timeout port, just like
    // the original spread + allSettled. A later enqueue is seen on the next tick.
    let wait = (|| {
        let snapshot = call(
            f.global()?.get(c"Array")?,
            c"from",
            &[call(drivers, c"values", &[])?],
        )?;
        let drained = call(promise, c"allSettled", &[snapshot])?;
        let drained = call(drained, c"then", &[continuation(f, |f, _| flag(f, true))?])?;
        let timeout = call(promise, c"withResolvers", &[])?;
        // A throw inside the old Promise executor rejects that Promise.
        match f.global()?.get(c"setTimeout")?.call_plain(&[
            timeout.get(c"resolve")?,
            num(f, remaining)?,
            flag(f, false)?,
        ]) {
            Ok(timer) => f.set(c"timer", timer)?,
            Err(e) => {
                call(timeout, c"reject", &[caught(f, e)?])?;
            }
        }
        call(
            promise,
            c"race",
            &[array(f, &[drained, timeout.get(c"promise")?])?],
        )
    })();
    let wait = match wait {
        Ok(wait) => wait,
        Err(e) => {
            let reason = caught(f, e)?;
            f.global()?
                .get(c"clearTimeout")?
                .call_plain(&[f.get(c"timer")?])?;
            return Err(reason.throw_error());
        }
    };
    call(
        wait,
        c"then",
        &[
            continuation(f, |f, value| {
                f.global()?
                    .get(c"clearTimeout")?
                    .call_plain(&[f.get(c"timer")?])?;
                f.set(c"timer", undefined(f)?)?;
                if !value.truthy()? {
                    flag(f, false)
                } else {
                    settle_tick(f)
                }
            })?,
            continuation(f, |f, e| {
                f.global()?
                    .get(c"clearTimeout")?
                    .call_plain(&[f.get(c"timer")?])?;
                Err(e.throw_error())
            })?,
        ],
    )
}

fn facade(p: L<'_>) -> Result<L<'_>> {
    let api = fields(p, &[])?;
    for (name, count) in [
        ("appendMessage", 2),
        ("annotateTurn", 4),
        ("clearAllIncrementalSaves", 0),
        ("clearIncrementalSave", 1),
        ("hasIncrementalSave", 1),
        ("hideMessages", 3),
        ("lastActivity", 2),
        ("latestAssistantAt", 1),
        ("latestAssistantConclusion", 2),
        ("load", 1),
        ("viewHistory", 1),
        ("projectedMessages", 2),
        ("paginate", 2),
        ("canDeleteSession", 1),
        ("deletionVerdict", 1),
        ("dropMessages", 3),
        ("mergeHistory", 3),
        ("registerSession", 1),
        ("removeSession", 1),
        ("replaceHistory", 3),
        ("scheduleIncrementalSave", 2),
        ("stop", 0),
    ] {
        let arity = match name {
            "annotateTurn" | "hideMessages" | "dropMessages" | "mergeHistory"
            | "replaceHistory" => 2,
            "projectedMessages" | "paginate" => 1,
            _ => count,
        };
        api.set_key(
            text(p, name)?,
            function(p, name, arity, count, move |p, a| {
                let mutation = match name {
                    "appendMessage" => Some(("append", vec![a[1]])),
                    "annotateTurn" => Some((
                        "replace",
                        vec![a[1], default_object(a[2])?, default_object(a[3])?],
                    )),
                    "hideMessages" => Some((
                        if a[2].optional(c"quiet")?.truthy()? {
                            "removeMany"
                        } else {
                            "hide"
                        },
                        vec![a[1]],
                    )),
                    "dropMessages" | "mergeHistory" | "replaceHistory" => Some((
                        match name {
                            "dropMessages" => "dropMessages",
                            "mergeHistory" => "mergeAll",
                            _ => "replaceAll",
                        },
                        vec![
                            a[1],
                            if a[2].truthy()? {
                                a[2]
                            } else {
                                fields(p, &[])?
                            },
                        ],
                    )),
                    "removeSession" => Some(("removeSession", vec![])),
                    _ => None,
                };
                if let Some((op, payload)) = mutation {
                    return call(
                        p.get(c"host")?,
                        c"mutate",
                        &[a[0], text(p, op)?, array(p, &payload)?],
                    );
                }
                match name {
                    "paginate" => a[1] = default_object(a[1])?,
                    "projectedMessages" if a[1].undefined()? => a[1] = flag(p, false)?,
                    "canDeleteSession" | "deletionVerdict" | "registerSession" => {
                        a[0] = string(a[0])?
                    }
                    _ => {}
                }
                let value = run(p, name, a)?;
                if name == "canDeleteSession" {
                    flag(p, value.is_true()?)
                } else {
                    Ok(value)
                }
            })?,
        )?;
    }
    for key in [c"clearHistory", c"rotateNativeContext"] {
        api.set(key, p.get(c"host")?.get(key)?)?;
    }
    api.set(c"service", p.get(c"service")?)?;
    api.set(
        c"settle",
        function(p, "settle", 0, 1, |p, a| settle(p, a[0]))?,
    )?;
    api.set(
        c"mountRoutes",
        function(p, "mountRoutes", 1, 1, |p, a| {
            let app = a[0];
            for key in [c"get", c"delete"] {
                if !callable(app.optional(key)?)? {
                    return Err(app.type_error(&format!(
                        "Express app.{} is required",
                        key.to_str().unwrap()
                    )));
                }
            }
            for (method, path, handler) in [
                (
                    c"delete",
                    "/api/sessions/:id/messages/:msgId",
                    c"deleteMessage",
                ),
                (c"get", "/api/sessions/:id/history", c"historyPage"),
                (c"get", "/api/sessions/:id/context-level", c"contextLevel"),
            ] {
                call(
                    app,
                    method,
                    &[text(p, path)?, p.get(c"host")?.get(handler)?],
                )?;
            }
            Ok(app)
        })?,
    )?;
    // Keep the public own-key order of the retired entry as well as its shape.
    let ordered = fields(p, &[])?;
    for key in [
        c"appendMessage",
        c"annotateTurn",
        c"clearAllIncrementalSaves",
        c"clearHistory",
        c"clearIncrementalSave",
        c"hasIncrementalSave",
        c"hideMessages",
        c"lastActivity",
        c"latestAssistantAt",
        c"latestAssistantConclusion",
        c"load",
        c"viewHistory",
        c"projectedMessages",
        c"mountRoutes",
        c"paginate",
        c"canDeleteSession",
        c"deletionVerdict",
        c"dropMessages",
        c"mergeHistory",
        c"registerSession",
        c"removeSession",
        c"replaceHistory",
        c"rotateNativeContext",
        c"scheduleIncrementalSave",
        c"service",
        c"settle",
        c"stop",
    ] {
        ordered.set(key, api.get(key)?)?;
    }
    ordered.freeze()
}

#[napi]
pub fn chat_history_runtime_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let replay = function(p, "buildReplayMessages", 2, 3, |p, a| {
        if a[2].undefined()? {
            a[2] = p.global()?.get(c"Date")?.get(c"now")?;
        }
        call(p.get(c"native")?, c"chatHistoryBuildReplayMessages", a)
    })?;
    p.set(c"replay", replay)?;
    let api = fields(
        p,
        &[
            ("DEFAULT_HISTORY_LIMIT", num(p, 10000.)?),
            ("DEFAULT_HISTORY_PAGE_SIZE", num(p, 5.)?),
            ("DEFAULT_INCREMENTAL_SAVE_DELAY_MS", num(p, 5000.)?),
            ("DEFAULT_MEMORY_DISTILL_BATCH", num(p, 10.)?),
            (
                "createChatHistoryRuntime",
                function(p, "createChatHistoryRuntime", 1, 1, |p, a| create(p, a[0]))?,
            ),
            ("buildReplayMessages", replay),
            (
                "publicCommittedMessage",
                function(p, "publicCommittedMessage", 1, 1, |p, a| {
                    call(p.get(c"native")?, c"chatHistoryPublicCommittedMessage", a)
                })?,
            ),
        ],
    )?;
    Ok(api.raw())
}

use super::*;
use std::ffi::CStr;

fn active_turn<'a>(host: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    let active = host.get(c"config")?.get(c"activeTurnForSession")?;
    if active.undefined()? {
        return null(host);
    }
    let turn = active.call_plain(args)?;
    if !turn.truthy()? {
        return null(host);
    }
    let lineage = turn.get(c"lineage")?;
    let task = turn.get(c"task")?;
    fields(
        host,
        &[
            ("turnId", turn.get(c"turnId")?),
            ("requestId", or(turn.get(c"requestId")?, text(host, "")?)?),
            (
                "originDispatchId",
                if lineage.optional(c"kind")?.is_string("dispatch")? {
                    lineage.get(c"operationId")?
                } else {
                    null(host)?
                },
            ),
            ("userText", or(turn.get(c"userText")?, text(host, "")?)?),
            ("taskId", or(task.optional(c"id")?, null(host)?)?),
            (
                "taskStart",
                flag(host, task.optional(c"start")?.is_true()?)?,
            ),
            ("taskSource", or(task.optional(c"source")?, null(host)?)?),
        ],
    )
}
fn observe<'a>(state: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(state, || {
        let cfg = state.get(c"options")?;
        let admission = args[0];
        let work = array(state)?;
        let board = cfg.get(c"taskBoard")?;
        for (name, receiver, method) in [
            (
                "task_board",
                board,
                board.optional(c"recordRouterAdmission")?,
            ),
            (
                "voice_admission",
                undef(state)?,
                cfg.get(c"recordRouterAdmission")?,
            ),
        ] {
            let response = async_result(state, || {
                if !callable(method)? {
                    return undef(state);
                }
                then(
                    method.call(receiver, &[admission])?,
                    text(state, name)?,
                    |name, a| {
                        if a[0].is_false()? {
                            return Err(error_value(
                                name,
                                &format!("{}_declined_admission", s(name)?),
                            )?
                            .throw_error());
                        }
                        undef(name)
                    },
                )
            })?;
            push(work, response)?;
        }
        let settled = call(state.global()?.get(c"Promise")?, c"allSettled", &[work])?;
        let done = fields(
            state,
            &[
                ("logger", state.get(c"host")?.get(c"logger")?),
                ("admission", admission),
            ],
        )?;
        then(settled, done, |done, a| {
            let admission = done.get(c"admission")?;
            let logger = done.get(c"logger")?;
            for (index, name) in ["task_board", "voice_admission"].iter().enumerate() {
                let item = a[0].element(index as u32)?;
                if !item.get(c"status")?.is_string("rejected")?
                    || !callable(logger.optional(c"warn")?)?
                {
                    continue;
                }
                let reason = item.get(c"reason")?;
                let message = reason.optional(c"message")?;
                let detail = fields(
                    done,
                    &[
                        ("observer", text(done, name)?),
                        (
                            "callerSessionId",
                            or(admission.optional(c"callerSessionId")?, null(done)?)?,
                        ),
                        (
                            "operationId",
                            or(admission.optional(c"operationId")?, null(done)?)?,
                        ),
                        (
                            "error",
                            if message.truthy()? {
                                message
                            } else {
                                string(reason)?
                            },
                        ),
                    ],
                )?;
                call(
                    logger,
                    c"warn",
                    &[text(done, "router_admission_observer_failed")?, detail],
                )?;
            }
            undef(done)
        })
    })
}

fn forwarded<'a>(
    runtime: L<'a>,
    field: Option<&'static CStr>,
    method: &'static CStr,
    n: usize,
) -> Result<L<'a>> {
    function(runtime, "", n, n, move |runtime, args| {
        let owner = if let Some(field) = field {
            runtime.get(field)?
        } else {
            runtime
        };
        call(owner, method, args)
    })
}
pub(super) fn configure<'a>(p: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    let cfg = default_object(args[0])?;
    p.set(c"imageBridge", or(cfg.get(c"imageBridge")?, null(p)?)?)?;
    p.set(c"records", or(cfg.get(c"records")?, null(p)?)?)?;
    let o = pick(
        cfg,
        &[
            c"records",
            c"dispatchToSession",
            c"createTask",
            c"dataRoot",
            c"crossMachineBridge",
            c"recordUserInput",
            c"subscribeDispatchProgress",
            c"imageBridge",
        ],
    )?;
    let orchestrator = cfg.get(c"orchestrationRuntime")?;
    o.set(c"operations", orchestrator.optional(c"operations")?)?;
    o.set(c"imageBridge", p.get(c"imageBridge")?)?;
    for (key, field, method, n) in [
        (c"completeDispatch", None, c"completeDispatch", 3),
        (
            c"detachedResult",
            Some(c"sessionScheduler"),
            c"detachedResult",
            3,
        ),
        (c"schedulerStatus", Some(c"sessionScheduler"), c"status", 1),
        (
            c"cancelQueuedEntry",
            Some(c"sessionScheduler"),
            c"cancelQueued",
            3,
        ),
        (c"registerExternalWait", None, c"register", 1),
        (c"getExternalWait", Some(c"waits"), c"get", 1),
        (c"listExternalWaits", None, c"listForSession", 1),
        (c"cancelExternalWait", None, c"cancel", 1),
    ] {
        o.set(key, forwarded(orchestrator, field, method, n)?)?;
    }
    let state = fields(p, &[("host", p), ("options", cfg)])?;
    o.set(c"onAdmitted", function(state, "onAdmitted", 1, 1, observe)?)?;
    o.set(c"secretTools", or(cfg.get(c"secretTools")?, null(p)?)?)?;
    for (key, source, default) in [
        (c"cancelActiveTurnFn", c"cancelActiveTurn", null(p)?),
        (
            c"onDispatchCancelled",
            c"onDispatchCancelled",
            function(p, "", 0, 0, |p, _| undef(p))?,
        ),
        (
            c"listSecrets",
            c"listSecrets",
            function(p, "", 0, 0, |p, _| array(p))?,
        ),
        (
            c"getTaskContext",
            c"getTaskContext",
            function(p, "", 0, 0, |p, _| resolved(null(p)?))?,
        ),
    ] {
        let value = cfg.get(source)?;
        o.set(key, if callable(value)? { value } else { default })?;
    }
    o.set(
        c"resolveContext",
        or(
            cfg.get(c"resolveContext")?,
            function(p, "", 1, 1, active_turn)?,
        )?,
    )?;
    let runtime = root(p)?.get(c"getRuntime")?.call_plain(&[o])?;
    p.set(c"runtime", runtime)?;
    undef(p)
}

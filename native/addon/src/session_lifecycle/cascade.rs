//! Hard deletion shared by the directory, account and session routes.
use crate::{host_api::*, js_iteration::IteratorRecord};
use napi_derive::napi;
use std::ffi::CStr;

fn ports(p: L<'_>) -> Result<L<'_>> {
    p.get(c"ports")
}

fn port<'a>(p: L<'a>, name: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    ports(p)?.get(name)?.call_plain(args)
}

fn id(p: L<'_>) -> Result<L<'_>> {
    p.get(c"record")?.get(c"id")
}

fn clear_timer<'a>(p: L<'a>, timer: L<'a>) -> Result<()> {
    if timer.truthy()? {
        port(p, c"clearInterval", &[timer])?;
    }
    Ok(())
}

fn remove_active_terminal<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let active = p.get(c"active")?;
    let clients = active.get(c"clients")?;
    if clients.truthy()? {
        IteratorRecord::open(clients, c"active.clients is not iterable", || {
            p.global()?.get(c"Symbol")?.get(c"iterator")
        })?
        .for_each(|client| {
            client.catch(|| call(client, c"terminate", &[]))?;
            Ok(())
        })?;
    }
    call(p.get(c"sessions")?, c"delete", &[id(p)?])?;
    settle_chat(p, &mut [])
}

fn destroy_terminal<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let active = p.get(c"active")?;
    if !active.truthy()? {
        return settle_chat(p, &mut []);
    }
    clear_timer(p, active.get(c"exitCheckTimer")?)?;
    let capture = active.get(c"captureTimer")?;
    if capture.truthy()? {
        clear_timer(p, capture)?;
        active.assign(c"captureTimer", null(p)?)?;
    }
    port(p, c"cleanupPushMonitor", &[id(p)?])?;
    then(port(p, c"stopOutputCapture", &[active])?, p, |p, _| {
        then(
            port(p, c"tmuxKillSession", &[id(p)?])?,
            p,
            remove_active_terminal,
        )
    })
}

fn settle_chat<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let chat = p.get(c"chat")?;
    let background = port(p, c"getBackgroundTasks", &[])?;
    if chat.truthy()? {
        let runner = chat.get(c"_activeRunner")?;
        port(
            p,
            c"assignKillReason",
            &[runner, text(p, "session_delete")?],
        )?;
        let attempt = chat.get(c"_activeRunner")?.optional(c"providerAttempt")?;
        if attempt.truthy()? {
            call(
                port(p, c"getProviderAttempts", &[])?,
                c"finishAttempt",
                &[
                    attempt,
                    fields(
                        p,
                        &[
                            ("outcome", text(p, "failed")?),
                            ("errorCategory", text(p, "cancelled")?),
                            ("reasonCode", text(p, "session_delete")?),
                        ],
                    )?,
                ],
            )?;
        }
        call(
            background,
            c"reapSessionShadows",
            &[
                id(p)?,
                fields(p, &[("reason", text(p, "session_delete")?)])?,
            ],
        )?;
        let process = chat.get(c"claudeProc")?;
        if process.truthy()? {
            p.catch(|| call(process, c"kill", &[text(p, "SIGTERM")?]))?;
        }
        call(port(p, c"getChatStream", &[])?, c"close", &[id(p)?])?;
        call(ports(p)?.get(c"chatReplay")?, c"drop", &[id(p)?])?;
        call(ports(p)?.get(c"chatSessions")?, c"delete", &[id(p)?])?;
    }
    call(background, c"stopSession", &[id(p)?])?;
    call(
        port(p, c"getWaitInjector", &[])?,
        c"cancelForSession",
        &[id(p)?],
    )?;
    let orchestration = port(p, c"getOrchestration", &[])?;
    if orchestration.truthy()? {
        then(
            call(orchestration, c"cancelForSession", &[id(p)?])?,
            p,
            remove_history,
        )
    } else {
        remove_history(p, &mut [])
    }
}

fn remove_history<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    call(port(p, c"getShare", &[])?, c"removeForSession", &[id(p)?])?;
    // Await the history FIFO so its tombstone only wins after accepted writes.
    let history = async_result(p, || {
        call(
            port(p, c"getHistoryRuntime", &[])?,
            c"removeSession",
            &[id(p)?],
        )
    })?;
    let history = recover(history, p, |p, a| {
        call(
            port(p, c"getHistoryService", &[])?,
            c"invalidate",
            &[id(p)?],
        )?;
        call(
            ports(p)?.get(c"logger")?,
            c"warn",
            &[
                text(p, "chat_history_delete_failed")?,
                fields(
                    p,
                    &[("sessionId", id(p)?), ("error", a[0].get(c"message")?)],
                )?,
            ],
        )
    })?;
    then(history, p, finish)
}

fn finish<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    port(p, c"teardownTriggers", &[id(p)?])?;
    port(p, c"purgeNotesForSession", &[id(p)?])?;
    if !p.get(c"options")?.get(c"removeRecord")?.is_false()? {
        call(ports(p)?.get(c"persistedSessions")?, c"delete", &[id(p)?])?;
    }
    call(ports(p)?.get(c"invalidSessions")?, c"delete", &[id(p)?])?;
    call(port(p, c"getWorkspaceStatus", &[])?, c"delete", &[id(p)?])?;
    let removal = p.get(c"removal")?;
    fields(
        p,
        &[
            ("ok", flag(p, true)?),
            (
                "operationId",
                fallback(removal.optional(c"operationId")?, V::Null)?,
            ),
            (
                "queueDepth",
                fallback(removal.optional(c"queueDepth")?, V::Number(0.))?,
            ),
            ("backup", fallback(removal.optional(c"backup")?, V::Null)?),
        ],
    )
}

fn after_removal<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    if !a[0].get(c"ok")?.truthy()? {
        return Ok(a[0]);
    }
    p.set(c"removal", a[0])?;
    destroy_terminal(p, &mut [])
}

fn removal_failure<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let error = a[0];
    let code = error.get(c"code")?;
    let reason = if code.is_string("SESSION_ACTIVE")? {
        "active"
    } else if code.is_string("SESSION_LEASED")? {
        "leased"
    } else {
        return Err(error.throw_error());
    };
    fields(
        p,
        &[
            ("ok", flag(p, false)?),
            ("blocked", flag(p, true)?),
            ("reasons", p.from_value(&V::Array(vec![V::from(reason)]))?),
            ("operationId", error.get(c"operationId")?),
            ("queueDepth", error.get(c"queueDepth")?),
            ("error", error.get(c"message")?),
        ],
    )
}

fn destroy<'a>(ports_arg: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(ports_arg, || {
        let record = a[0];
        let options = default_object(a[2])?;
        let p = fields(
            ports_arg,
            &[
                ("ports", ports_arg),
                ("record", record),
                ("options", options),
            ],
        )?;
        let persisted = ports_arg.get(c"persistedSessions")?;
        let references = call(
            p.global()?.get(c"Array")?,
            c"from",
            &[call(persisted, c"values", &[])?],
        )?;
        let referenced = call(
            references,
            c"some",
            &[function(p, "referencesWorkspace", 1, 1, |p, a| {
                flag(p, a[0].get(c"workspaceOwnerSessionId")?.equals(id(p)?)?)
            })?],
        )?;
        if referenced.truthy()?
            || record
                .get(c"retiredWorktrees")?
                .optional(c"length")?
                .truthy()?
        {
            let code = "shell_workspace_referenced";
            return fields(
                p,
                &[
                    ("ok", flag(p, false)?),
                    ("blocked", flag(p, true)?),
                    ("code", text(p, code)?),
                    ("reasons", p.from_value(&V::Array(vec![V::from(code)]))?),
                ],
            );
        }
        let history_check = || -> Result<()> {
            let history = port(p, c"getHistoryService", &[])?;
            if !history.nullish()? {
                call(history, c"assertCanDeleteSession", &[id(p)?])?;
            }
            Ok(())
        };
        if let Err(error) = history_check() {
            let error = match p.exception_value()? {
                Some(value) => value,
                None => error_value(p, &error.reason)?,
            };
            return port(p, c"historyRefusal", &[error]);
        }
        let sessions = port(p, c"getSessions", &[])?;
        p.set(c"sessions", sessions)?;
        p.set(c"active", call(sessions, c"get", &[id(p)?])?)?;
        p.set(
            c"chat",
            call(ports_arg.get(c"chatSessions")?, c"get", &[id(p)?])?,
        )?;
        p.set(c"removal", null(p)?)?;
        if record.get(c"worktreePath")?.truthy()?
            && record.get(c"branch")?.truthy()?
            && port(p, c"slotOwnsWorktree", &[record])?.truthy()?
        {
            let directory = a[1];
            let removal = async_result(p, || {
                port(
                    p,
                    c"gitWorktreeRemove",
                    &[
                        directory.get(c"path")?,
                        record.get(c"worktreePath")?,
                        record.get(c"branch")?,
                        fields(
                            p,
                            &[
                                ("sessionId", id(p)?),
                                ("baseBranch", directory.get(c"baseBranch")?),
                                ("force", flag(p, options.get(c"force")?.truthy()?)?),
                                ("activeCheck", null(p)?),
                            ],
                        )?,
                    ],
                )
            })?;
            return call(
                resolved(removal)?,
                c"then",
                &[
                    function(p, "afterWorktreeRemoval", 1, 1, after_removal)?,
                    function(p, "worktreeRemovalFailure", 1, 1, removal_failure)?,
                ],
            );
        }
        destroy_terminal(p, &mut [])
    })
}

#[napi]
pub fn session_cascade_disposer(env: Env, ports_arg: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(function(
        L::new(&env, ports_arg),
        "destroySessionCascade",
        2,
        3,
        destroy,
    )?
    .raw())
}

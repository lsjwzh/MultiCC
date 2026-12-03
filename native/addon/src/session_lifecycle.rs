//! Single-session lifecycle owner. Host handles stay live across continuations;
//! policy, mutation callbacks, teardown order and route registration are Rust-owned.
use crate::event_push_ports::util::*;
use napi_derive::napi;
use std::ffi::CStr;
mod cascade;
mod relocate;
mod restart;
fn deps(p: L<'_>) -> Result<L<'_>> {
    p.get(c"deps")
}
fn dep<'a>(p: L<'a>, key: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    deps(p)?.get(key)?.call_plain(args)
}
fn lookup<'a>(p: L<'a>, key: &CStr) -> Result<L<'a>> {
    get(deps(p)?.get(key)?, p.get(c"id")?)
}
fn forget(p: L<'_>, key: &CStr) -> Result<()> {
    delete(deps(p)?.get(key)?, p.get(c"id")?)?;
    Ok(())
}
fn record(p: L<'_>) -> Result<L<'_>> {
    p.get(c"record")
}
fn mutate(p: L<'_>, reason: &str, action: Action) -> Result<()> {
    call(
        deps(p)?.get(c"sessionPersistence")?,
        c"mutate",
        &[text(p, reason)?, function(p, "mutate", 1, 1, action)?],
    )?;
    Ok(())
}
fn close(p: L<'_>) -> Result<L<'_>> {
    call(dep(p, c"getChatStream", &[])?, c"close", &[p.get(c"id")?])
}
fn replay(p: L<'_>, method: &CStr) -> Result<()> {
    call(deps(p)?.get(c"replay")?, method, &[p.get(c"id")?])?;
    Ok(())
}
fn finish<'a>(p: L<'a>, chat: L<'a>, reason: &str) -> Result<()> {
    let attempt = chat
        .optional(c"_activeRunner")?
        .optional(c"providerAttempt")?;
    if attempt.truthy()? {
        p.catch(|| {
            dep(
                p,
                c"finishProviderAttempt",
                &[
                    attempt,
                    fields(
                        p,
                        &[
                            ("outcome", text(p, "failed")?),
                            ("errorCategory", text(p, "cancelled")?),
                            ("reasonCode", text(p, reason)?),
                        ],
                    )?,
                ],
            )
        })?;
    }
    Ok(())
}
fn reap(p: L<'_>, reason: &str) -> Result<()> {
    p.catch(|| {
        dep(
            p,
            c"reapBackgroundTasks",
            &[p.get(c"id")?, text(p, reason)?],
        )
    })?;
    Ok(())
}
fn kill(chat: L<'_>) -> Result<()> {
    let proc = chat.get(c"claudeProc")?;
    if proc.truthy()? {
        chat.catch(|| call(proc, c"kill", &[text(chat, "SIGTERM")?]))?;
    }
    Ok(())
}
fn reply<'a>(p: L<'a>, status: u16, body: L<'a>) -> Result<L<'a>> {
    send(
        p.get(c"res")?,
        if status == 200 {
            None
        } else {
            Some(status as i32)
        },
        body,
    )
}
fn bad<'a>(p: L<'a>, status: u16, message: &str) -> Result<L<'a>> {
    reply(p, status, fields(p, &[("error", text(p, message)?)])?)
}
fn event<'a>(p: L<'a>, kind: &str, fallback: L<'a>) -> Result<()> {
    dep(
        p,
        c"appendEvent",
        &[
            record(p)?.get(c"dirId")?,
            text(p, kind)?,
            or(record(p)?.get(c"label")?, fallback)?,
            null(p)?,
        ],
    )?;
    Ok(())
}
fn force(req: L<'_>) -> Result<bool> {
    Ok(req.get(c"query")?.get(c"force")?.is_string("1")?
        || req.get(c"body")?.optional(c"force")?.is_true()?)
}
fn remove(p: L<'_>) -> Result<L<'_>> {
    let session = lookup(p, c"sessions")?;
    let chat = lookup(p, c"chatSessions")?;
    let rec = lookup(p, c"persistedSessions")?;
    if !session.truthy()? && !chat.truthy()? && !rec.truthy()? {
        return bad(p, 404, "Session not found");
    }
    let forced = force(p.get(c"req")?)?;
    let p = copy(
        p,
        &[
            ("session", session),
            ("chat", chat),
            ("record", rec),
            ("force", flag(p, forced)?),
        ],
    )?;
    if rec.optional(c"type")?.is_string("commander")? {
        return bad(
            p,
            400,
            "Commander 会话不可单独删除，只能随其所属工作区一起删除",
        );
    }
    if rec.optional(c"taskBoundTaskId")?.truthy()? && !forced {
        return reply(p,400,fields(p,&[("code",text(p,"task_bound_session")?),("taskId",rec.get(c"taskBoundTaskId")?),("error",text(p,"task-bound 会话不可单独删除（任务 1:1 绑定）；请删除所属任务，或在会话内使用清空历史；force=1 只用于清理绑定任务已不存在的遗留会话")?)])?);
    }
    if rec.truthy()? {
        let dir = get(deps(p)?.get(c"directories")?, rec.get(c"dirId")?)?;
        if !dir.truthy()? {
            return bad(p, 404, "directory not found");
        }
        return then(
            dep(
                p,
                c"destroySessionCascade",
                &[
                    rec,
                    dir,
                    fields(
                        p,
                        &[
                            ("force", flag(p, forced)?),
                            ("removeRecord", flag(p, false)?),
                        ],
                    )?,
                ],
            )?,
            p,
            |p, a| {
                if !a[0].get(c"ok")?.truthy()? {
                    return reply(p, 409, a[0]);
                }
                mutate(p, "http.delete-session", |p, a| {
                    call(a[0], c"delete", &[p.get(c"id")?])
                })?;
                event(p, "session_deleted", record(p)?.get(c"id")?)?;
                reply(p, 200, copy(a[0], &[("forced", p.get(c"force")?)])?)
            },
        );
    }
    if session.truthy()? {
        then(dep(p, c"tmuxKillSession", &[p.get(c"id")?])?, p, |p, _| {
            let clients = or(p.get(c"session")?.get(c"clients")?, array(p)?)?;
            clients.for_each(|client| {
                p.catch(|| call(client, c"terminate", &[]))?;
                Ok(())
            })?;
            remove_live(p)
        })
    } else {
        remove_live(p)
    }
}
fn remove_live(p: L<'_>) -> Result<L<'_>> {
    let chat = p.get(c"chat")?;
    if chat.truthy()? {
        finish(p, chat, "session_delete")?;
    }
    reap(p, "session_delete")?;
    if chat.truthy()? {
        kill(chat)?;
        close(p)?;
        replay(p, c"drop")?;
    }
    forget(p, c"sessions")?;
    forget(p, c"chatSessions")?;
    reply(
        p,
        200,
        fields(p, &[("ok", flag(p, true)?), ("forced", p.get(c"force")?)])?,
    )?;
    undef(p)
}
fn mount<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    for (method, path) in [
        (c"delete", "/api/sessions/:id"),
        (c"post", "/api/sessions/:id/relocate"),
        (c"post", "/api/sessions/:id/restart"),
        (c"post", "/api/sessions/:id/restart-spawn"),
    ] {
        // Route selection stays in Rust; callbacks retain the runtime and host objects.
        let state = copy(p, &[("route", text(p, path)?)])?;
        let handler = function(state, "sessionLifecycle", 2, 2, |p, a| {
            async_result(p, || {
                let p = copy(
                    p,
                    &[
                        ("req", a[0]),
                        ("res", a[1]),
                        ("id", a[0].get(c"params")?.get(c"id")?),
                    ],
                )?;
                match s(p.get(c"route")?)?.as_str() {
                    "/api/sessions/:id" => remove(p),
                    "/api/sessions/:id/relocate" => relocate::route(p),
                    "/api/sessions/:id/restart" => restart::terminal(p),
                    _ => restart::spawn(p),
                }
            })
        })?;
        call(
            a[0],
            method,
            &[text(p, path)?, dep(p, c"asyncHandler", &[handler])?],
        )?;
    }
    p.get(c"api")
}
fn create<'a>(ports: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let raw = or(a[0], obj(ports)?)?;
    let d = pick(
        raw,
        &[
            c"sessions",
            c"chatSessions",
            c"persistedSessions",
            c"directories",
            c"invalidSessions",
            c"sessionPersistence",
            c"getChatStream",
            c"hasLiveBackgroundTasks",
            c"reapBackgroundTasks",
            c"asyncHandler",
            c"destroySessionCascade",
            c"tmuxKillSession",
            c"appendEvent",
            c"ensureDirGitReady",
            c"gitRelocateWorktree",
            c"gitWorktreeAdd",
            c"fs",
            c"broadcastTo",
            c"stopOutputCapture",
            c"assignKillReason",
            c"finishProviderAttempt",
            c"createSession",
            c"cwdForSession",
            c"cleanupPushMonitor",
            c"getSessionGitRuntime",
            c"replay",
            c"getSessionWorkHost",
        ],
    )?;
    let git = raw.get(c"sessionGitRuntime")?;
    if !git.undefined()? {
        d.set(
            c"getSessionGitRuntime",
            function(git, "getSessionGitRuntime", 0, 0, |git, _| Ok(git))?,
        )?;
    }
    let replay = d.get(c"replay")?;
    if !replay.truthy()? || !callable(replay.get(c"clear")?)? || !callable(replay.get(c"drop")?)? {
        return Err(d.type_error("[session-lifecycle] replay hub is required"));
    }
    let supplied_guard = raw.get(c"codexRolloutGuard")?;
    let guard = if supplied_guard.truthy()? {
        supplied_guard
    } else {
        ports.get(c"createGuard")?.call_plain(&[obj(d)?])?
    };
    for key in [
        c"sessions",
        c"chatSessions",
        c"persistedSessions",
        c"directories",
        c"invalidSessions",
    ] {
        let v = d.get(key)?;
        if !v.truthy()? || !callable(v.get(c"get")?)? || !callable(v.get(c"delete")?)? {
            return Err(d.type_error(&format!(
                "[session-lifecycle] {} map is required",
                key.to_string_lossy()
            )));
        }
    }
    for (key, method, message) in [
        (
            c"sessionPersistence",
            c"mutate",
            "sessionPersistence.mutate",
        ),
        (c"fs", c"existsSync", "fs.existsSync"),
    ] {
        let v = d.get(key)?;
        if !v.truthy()? || !callable(v.get(method)?)? {
            return Err(d.type_error(&format!("[session-lifecycle] {message} is required")));
        }
    }
    for key in [
        c"getChatStream",
        c"hasLiveBackgroundTasks",
        c"reapBackgroundTasks",
        c"asyncHandler",
        c"destroySessionCascade",
        c"tmuxKillSession",
        c"appendEvent",
        c"ensureDirGitReady",
        c"gitRelocateWorktree",
        c"gitWorktreeAdd",
        c"broadcastTo",
        c"stopOutputCapture",
        c"assignKillReason",
        c"finishProviderAttempt",
        c"createSession",
        c"cwdForSession",
        c"cleanupPushMonitor",
        c"getSessionGitRuntime",
    ] {
        if !callable(d.get(key)?)? {
            return Err(d.type_error(&format!(
                "[session-lifecycle] {} must be a function",
                key.to_string_lossy()
            )));
        }
    }
    let p = fields(
        d,
        &[("ports", ports), ("deps", spread(d)?), ("guard", guard)],
    )?;
    let api = methods(
        p,
        &[
            ("mountRoutes", 1, mount),
            ("releaseTaskBoundSession", 1, |p, _| {
                async_result(p, || {
                    fields(
                        p,
                        &[
                            ("ok", flag(p, false)?),
                            ("code", text(p, "task_history_retained")?),
                        ],
                    )
                })
            }),
        ],
    )?;
    // Public arity is two (opts has a default) but the callback reads three args.
    api.set(
        c"relocateSessionWorkspace",
        function(p, "relocateSessionWorkspace", 2, 3, relocate::public)?,
    )?;
    p.set(c"api", api)?;
    Ok(api)
}
#[napi]
pub fn session_lifecycle_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(methods(
        L::new(&env, ports),
        &[("createSessionLifecycleRuntime", 1, create)],
    )?
    .raw())
}

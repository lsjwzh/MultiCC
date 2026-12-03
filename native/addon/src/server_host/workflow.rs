//! Live callbacks that coordinate the native owners used by the compatibility host.
use crate::{
    event_push_ports::util::{cat, matches, or, slice},
    host_api::*,
    host_methods::variadic_method,
    js_iteration::IteratorRecord,
};
use napi_derive::napi;

#[napi]
pub fn host_voice_base_url(env: Env, get_port: Unknown<'_>) -> Result<sys::napi_value> {
    let get_port = L::new(&env, get_port);
    Ok(function(get_port, "getBaseUrl", 0, 0, |get_port, _| {
        cat(
            get_port,
            &[
                text(get_port, "http://127.0.0.1:")?,
                get_port.call_plain(&[])?,
            ],
        )
    })?
    .raw())
}

#[napi]
pub fn host_claude_credential_written(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(function(p, "onCredentialWritten", 1, 1, |p, a| {
        let recorder = p.get(c"limitRecorder")?;
        let release = recorder.get(c"releaseProviderFailure")?;
        let provider = call(
            p.get(c"catalog")?,
            c"accountProviderId",
            &[text(p, "claude")?, a[0]],
        )?;
        release.call(recorder, &[fields(p, &[("providerId", provider)])?])
    })?
    .raw())
}

#[napi]
pub fn host_request_peer_gate(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(
        function(L::new(&env, ports), "isRequestPeerAllowed", 1, 1, |p, a| {
            if !p.get(c"networkPolicy")?.get(c"lanOnly")?.truthy()? {
                return flag(p, true);
            }
            p.get(c"isPrivateRequestPeer")?.call_plain(a)
        })?
        .raw(),
    )
}

#[napi]
pub fn host_session_run_state(env: Env, owner: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(function(
        L::new(&env, owner),
        "getSessionRunState",
        1,
        1,
        |get_owner, a| {
            let owner = get_owner.call_plain(&[])?;
            let state = if owner.nullish()? {
                undef(get_owner)?
            } else {
                call(owner, c"getRunState", a)?
            };
            fallback(state, V::from("idle"))
        },
    )?
    .raw())
}

#[napi]
pub fn host_chat_turn_annotation(env: Env, owner: Unknown<'_>) -> Result<sys::napi_value> {
    let lookup = L::new(&env, owner);
    Ok(
        variadic_method(&env, lookup, "annotateChatTurn", 0, |lookup, a| {
            async_result(lookup, || {
                let history = lookup.call_plain(&[])?;
                if history.truthy()? {
                    call(history, c"annotateTurn", a)
                } else {
                    array(lookup)
                }
            })
        })?
        .raw(),
    )
}

#[napi]
pub fn host_background_session_ports(env: Env, owner: Unknown<'_>) -> Result<sys::napi_value> {
    let lookup = L::new(&env, owner);
    Ok(methods(
        lookup,
        &[
            ("hasLiveBackgroundTasks", 1, |p, a| {
                let owner = p.call_plain(&[])?;
                flag(
                    p,
                    !owner.nullish()? && call(owner, c"hasProcessBackgroundTasks", a)?.is_true()?,
                )
            }),
            ("reapBackgroundTasks", 2, |p, a| {
                let owner = p.call_plain(&[])?;
                if owner.nullish()? {
                    return num(p, 0.);
                }
                let options = fields(p, &[("reason", a[1])])?;
                fallback(
                    call(owner, c"reapSessionShadows", &[a[0], options])?,
                    V::Number(0.),
                )
            }),
            ("getActiveBackgroundTasks", 1, |p, a| {
                let owner = p.call_plain(&[])?;
                if !owner.nullish()? {
                    let tasks = call(owner, c"listActiveBackgroundTasks", a)?;
                    if tasks.truthy()? {
                        return Ok(tasks);
                    }
                }
                array(p)
            }),
        ],
    )?
    .raw())
}

#[napi]
pub fn host_background_runtime_ports(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(methods(
        L::new(&env, ports),
        &[
            ("observeTask", 1, |p, a| {
                call(
                    p.get(c"getOrchestrationRuntime")?.call_plain(&[])?,
                    c"observeTask",
                    a,
                )
            }),
            ("noteBgResultInjected", 1, |p, a| {
                call(p.get(c"waitInjector")?, c"noteBgResultInjected", a)
            }),
            ("deliverSystem", 3, |p, a| {
                call(p.get(c"delivery")?, c"deliverSystem", a)
            }),
            ("tmpdir", 0, |p, _| text(p, "/tmp")),
            ("getuid", 0, |p, _| call(p.get(c"process")?, c"getuid", &[])),
        ],
    )?
    .raw())
}

#[napi]
pub fn host_task_git_merge(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(function(L::new(&env, ports), "gitMergeBack", 3, 3, |p, a| {
        let merge = p.get(c"gitMergeBack")?;
        let options = spread(a[2])?;
        let admission = p.get(c"getAdmission")?.call_plain(&[])?;
        let evidence = if admission.nullish()? {
            undef(p)?
        } else {
            call(admission, c"mergeHooks", &[a[1].get(c"id")?])?
        };
        options.set(c"evidence", evidence)?;
        merge.call_plain(&[a[0], a[1], options])
    })?
    .raw())
}

#[napi]
pub fn host_chat_progress_subscription(env: Env, bus: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(
        function(L::new(&env, bus), "subscribeChat", 1, 1, |bus, a| {
            let event = text(bus, "chat:stream-progress")?;
            call(bus, c"on", &[event, a[0]])?;
            let ctx = fields(bus, &[("bus", bus), ("event", event), ("listener", a[0])])?;
            function(ctx, "unsubscribe", 0, 0, |p, _| {
                call(
                    p.get(c"bus")?,
                    c"off",
                    &[p.get(c"event")?, p.get(c"listener")?],
                )
            })
        })?
        .raw(),
    )
}

#[napi]
pub fn host_cron_broken_notifier(env: Env, push: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(function(L::new(&env, push), "notifyBroken", 1, 1, |p, a| {
        let notify = p.get(c"notify")?;
        let info = a[0];
        let session = info.optional(c"sessionId")?;
        let id = if session.truthy()? {
            session
        } else {
            fallback(info.optional(c"taskId")?, V::from("cron"))?
        };
        notify.call(p, &[id, text(p, "error")?, info.optional(c"message")?])
    })?
    .raw())
}

#[napi]
pub fn host_bound_task_title(env: Env, get_runtime: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(function(
        L::new(&env, get_runtime),
        "boundTaskTitleFor",
        1,
        1,
        |lookup, a| {
            let runtime = lookup.call_plain(&[])?;
            let tasks = if runtime.nullish()? {
                undef(lookup)?
            } else {
                call(runtime, c"getBoard", &[])?.optional(c"tasks")?
            };
            let title = if tasks.nullish()? {
                undef(lookup)?
            } else {
                tasks.get_key(a[0])?.optional(c"title")?
            };
            fallback(title, V::from(""))
        },
    )?
    .raw())
}

#[napi]
pub fn host_chat_history_ports(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let history = defaulted_methods(
        p,
        &[
            ("loadChatHistory", 1, 1, |p, a| {
                call(p.get(c"runtime")?.call_plain(&[])?, c"load", a)
            }),
            ("viewChatHistory", 1, 1, |p, a| {
                call(p.get(c"runtime")?.call_plain(&[])?, c"viewHistory", a)
            }),
            ("replaceHistory", 3, 3, |p, a| {
                call(p.get(c"runtime")?.call_plain(&[])?, c"replaceHistory", a)
            }),
            ("mergeHistory", 3, 3, |p, a| {
                call(p.get(c"runtime")?.call_plain(&[])?, c"mergeHistory", a)
            }),
            ("paginateChatHistory", 2, 2, |p, a| {
                call(p.get(c"runtime")?.call_plain(&[])?, c"paginate", a)
            }),
            ("clearIncrementalSave", 1, 1, |p, a| {
                let runtime = p.get(c"runtime")?.call_plain(&[])?;
                if runtime.nullish()? {
                    undef(p)
                } else {
                    call(runtime, c"clearIncrementalSave", a)
                }
            }),
            ("dropHistoryMessages", 3, 3, |p, a| {
                call(p.get(c"runtime")?.call_plain(&[])?, c"dropMessages", a)
            }),
            ("canDeleteHistory", 1, 1, |p, a| {
                call(p.get(c"runtime")?.call_plain(&[])?, c"deletionVerdict", a)
            }),
            ("deleteHistory", 1, 1, |p, a| {
                call(p.get(c"runtime")?.call_plain(&[])?, c"removeSession", a)
            }),
            ("chatLastActivity", 2, 2, |p, a| {
                call(p.get(c"runtime")?.call_plain(&[])?, c"lastActivity", a)
            }),
            ("scheduleIncrementalSave", 2, 2, |p, a| {
                call(
                    p.get(c"runtime")?.call_plain(&[])?,
                    c"scheduleIncrementalSave",
                    a,
                )
            }),
            ("appendChatMessage", 2, 2, |p, a| {
                call(p.get(c"context")?.call_plain(&[])?, c"appendMessage", a)
            }),
            ("appendHistory", 2, 2, |p, a| {
                call(p.get(c"runtime")?.call_plain(&[])?, c"appendMessage", a)
            }),
            ("displayHistory", 2, 2, |p, a| {
                call(p.get(c"runtime")?.call_plain(&[])?, c"projectedMessages", a)
            }),
            ("containsDelivery", 2, 2, |p, a| {
                call(p.get(c"service")?.call_plain(&[])?, c"containsDelivery", a)
            }),
            ("snapshotTaskHistory", 2, 3, |p, a| {
                let turn = with_default(a[2], null(p)?)?;
                call(
                    p.get(c"service")?.call_plain(&[])?,
                    c"taskContextSnapshot",
                    &[a[0], a[1], turn],
                )
            }),
        ],
    )?;
    let hide = variadic_method(&env, p, "hideHistory", 0, |p, a| {
        call(p.get(c"runtime")?.call_plain(&[])?, c"hideMessages", a)
    })?;
    history.set(c"hideHistory", hide)?;
    Ok(history.raw())
}

#[napi]
pub fn host_task_session_ports(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(methods(
        L::new(&env, ports),
        &[
            ("getChatState", 1, |p, a| {
                call(p.get(c"chatSessions")?, c"get", a)
            }),
            ("getRecord", 1, |p, a| call(p.get(c"records")?, c"get", a)),
            ("closeExecution", 1, |p, a| {
                call(p.get(c"chatStream")?, c"closeAndWait", a)
            }),
            ("resetChatState", 1, |p, a| {
                call(p.get(c"chatSessions")?, c"delete", a)
            }),
        ],
    )?
    .raw())
}

#[napi]
pub fn host_task_graph_ports(env: Env, get_shell: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(methods(
        L::new(&env, get_shell),
        &[
            ("taskGraphData", 0, |get_shell, _| {
                call(get_shell.call_plain(&[])?, c"taskGraphData", &[])
            }),
            ("getSnapshot", 1, |get_shell, a| {
                call(get_shell.call_plain(&[])?, c"getSnapshot", a)
            }),
        ],
    )?
    .raw())
}

#[napi]
pub fn host_skill_sync_detached(env: Env, lookup: Unknown<'_>) -> Result<sys::napi_value> {
    let lookup = L::new(&env, lookup);
    Ok(function(lookup, "startDetached", 1, 1, |lookup, a| {
        call(lookup.call_plain(&[])?, c"startDetached", a)
    })?
    .raw())
}

#[napi]
pub fn host_task_deletion_ports(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(methods(
        L::new(&env, ports),
        &[
            ("persist", 0, |p, _| {
                p.get(c"save")?.call_plain(&[text(p, "task-delete")?])
            }),
            ("resetTaskState", 1, |p, a| {
                call(
                    p.get(c"getTaskStates")?.call_plain(&[])?,
                    c"resetTaskState",
                    a,
                )
            }),
        ],
    )?
    .raw())
}

#[napi]
pub fn host_task_board_ports(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let readers = methods(
        p,
        &[
            ("getPinnedTaskIds", 0, |p, _| {
                p.get(c"readStoredPinIds")?
                    .call_plain(&[p.get(c"pinsFile")?])
            }),
            ("listShellTasks", 0, |p, _| {
                call(p.get(c"getShell")?.call_plain(&[])?, c"listTasks", &[])
            }),
            ("getTaskRetentionStart", 0, |p, _| {
                call(p.get(c"getShell")?.call_plain(&[])?, c"retentionStart", &[])
            }),
            ("getTaskRetentionActivity", 1, |p, a| {
                call(
                    p.get(c"getShell")?.call_plain(&[])?,
                    c"retentionActivity",
                    a,
                )
            }),
            ("relocateSessionWorkspace", 3, |p, a| {
                call(p.get(c"sessionLifecycle")?, c"relocateSessionWorkspace", a)
            }),
            ("relocateShellTask", 3, |p, a| {
                call(p.get(c"getShell")?.call_plain(&[])?, c"relocateTask", a)
            }),
        ],
    )?;
    let resolve = variadic_method(&env, p, "resolveSessionQueue", 0, |p, a| {
        call(p.get(c"getWork")?.call_plain(&[])?, c"resolveTask", a)
    })?;
    readers.set(c"resolveSessionQueue", resolve)?;
    Ok(readers.raw())
}

#[napi]
pub fn host_chat_history_policy(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(methods(
        L::new(&env, ports),
        &[
            ("retentionPolicy", 1, |p, a| {
                p.get(if a[0].equals(p.get(c"auxSessionId")?)? {
                    c"auxLimit"
                } else {
                    c"historyLimit"
                })
            }),
            ("projectMessages", 2, |p, a| {
                let record = call(p.get(c"records")?, c"get", &a[..1])?;
                let per_turn = record.optional(c"cli")?.is_string("codex-exp")?;
                let options = fields(p, &[("perTurn", flag(p, per_turn)?)])?;
                p.get(c"projectHistoryUsage")?.call_plain(&[a[1], options])
            }),
        ],
    )?
    .raw())
}

#[napi]
pub fn host_classify_workspace_ports(env: Env, lookup: Unknown<'_>) -> Result<sys::napi_value> {
    let lookup = L::new(&env, lookup);
    Ok(methods(
        lookup,
        &[
            ("getSessionSummaries", 0, |get_workspace, _| {
                get_workspace.call_plain(&[])?.get(c"summaries")
            }),
            ("setSessionSummary", 2, |get_workspace, a| {
                call(get_workspace.call_plain(&[])?, c"setSummary", a)
            }),
            ("setSessionStatus", 2, |get_workspace, a| {
                call(get_workspace.call_plain(&[])?, c"setStatus", a)
            }),
            ("workspaceBroadcast", 2, |get_workspace, a| {
                call(get_workspace.call_plain(&[])?, c"broadcast", a)
            }),
        ],
    )?
    .raw())
}

#[napi]
pub fn host_classify_turn_ports(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(methods(
        p,
        &[
            ("triggerPush", 4, |p, a| {
                p.get(c"getPushRuntime")?
                    .call_plain(&[])?
                    .get(c"notify")?
                    .call_plain(a)
            }),
            ("evaluateTurnApiError", 1, |p, a| {
                p.get(c"getApiErrorHost")?
                    .call_plain(&[])?
                    .get(c"evaluateTurnApiError")?
                    .call_plain(a)
            }),
            ("turnHasSideEffects", 1, |p, a| {
                p.get(c"getApiErrorHost")?
                    .call_plain(&[])?
                    .get(c"turnHasSideEffects")?
                    .call_plain(a)
            }),
        ],
    )?
    .raw())
}

#[napi]
pub fn host_classify_task_ports(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(methods(
        p,
        &[
            ("appendClassifyHistory", 3, |p, a| {
                call(
                    p.get(c"getTaskStates")?.call_plain(&[])?,
                    c"appendClassifyHistory",
                    a,
                )
            }),
            ("getDirectories", 0, |p, _| {
                let values = call(p.get(c"directories")?, c"values", &[])?;
                crate::event_push_ports::util::list(values)
            }),
            ("writeTaskMemoryCandidate", 3, |p, a| {
                let distiller = p.get(c"getDistiller")?.call_plain(&[])?;
                let record = distiller.get(c"record")?;
                let dir_id = call(p.get(c"records")?, c"get", &[a[0]])?.optional(c"dirId")?;
                let input = fields(
                    p,
                    &[
                        ("dirId", dir_id),
                        ("taskId", a[1]),
                        ("text", a[2]),
                        ("tag", text(p, "aux")?),
                    ],
                )?;
                record.call(distiller, &[input])
            }),
        ],
    )?
    .raw())
}

#[napi]
pub fn host_workspace_task_view_ports(env: Env, lookup: Unknown<'_>) -> Result<sys::napi_value> {
    let lookup = L::new(&env, lookup);
    Ok(methods(
        lookup,
        &[
            ("resolveStateTarget", 1, |get_shell, a| {
                call(get_shell.call_plain(&[])?, c"stateTarget", a)
            }),
            ("stateSources", 1, |get_shell, a| {
                call(get_shell.call_plain(&[])?, c"stateSources", a)
            }),
        ],
    )?
    .raw())
}

#[napi]
pub fn host_bridge_clear_history(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(
        function(L::new(&env, ports), "clearBridgeHistory", 1, 1, |p, a| {
            let history = p.get(c"history")?;
            let clear = history.get(c"clearHistory")?;
            let options = fields(p, &[("keep", num(p, 0.)?)])?;
            let active_chat = call(p.get(c"chatSessions")?, c"get", a)?;
            clear.call(history, &[a[0], options, active_chat])
        })?
        .raw(),
    )
}

#[napi]
pub fn host_mount_chat_bridges(env: Env, ports: Unknown<'_>) -> Result<()> {
    let p = L::new(&env, ports);
    let bridges = p.get(c"bridges")?;
    for (key, name) in [
        (c"wechat", "wechat"),
        (c"feishu", "feishu"),
        (c"telegram", "telegram"),
        (c"discord", "discord"),
        (c"slack", "slack"),
    ] {
        let bridge = bridges.get(key)?;
        let source = text(p, &format!("bridge.{name}-session-state"))?;
        let ctx = fields(p, &[("save", p.get(c"save")?), ("source", source)])?;
        let save = function(ctx, "savePersistedSessions", 0, 0, |ctx, _| {
            ctx.get(c"save")?.call_plain(&[ctx.get(c"source")?])
        })?;
        let config = fields(
            p,
            &[
                ("persistedSessions", p.get(c"persistedSessions")?),
                ("chatSessions", p.get(c"chatSessions")?),
                ("clearBridgeHistory", p.get(c"clearBridgeHistory")?),
                ("savePersistedSessions", save),
                ("chatBroadcast", p.get(c"chatBroadcast")?),
                ("port", p.get(c"port")?),
            ],
        )?;
        call(bridge, c"init", &[config])?;
        let app = p.get(c"app")?;
        app.get(c"use")?.call(
            app,
            &[text(p, &format!("/api/{name}"))?, bridge.get(c"router")?],
        )?;
    }
    Ok(())
}

#[napi]
pub fn host_server_readiness(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(methods(
        L::new(&env, ports),
        &[
            ("isReady", 0, |p, _| {
                let ready = p.get(c"serviceReady")?.call_plain(&[])?;
                if !ready.truthy()? {
                    return Ok(ready);
                }
                if call(p.get(c"authSecurity")?, c"shuttingDown", &[])?.truthy()? {
                    return flag(p, false);
                }
                call(p.get(c"commanderMigration")?, c"snapshot", &[])?.get(c"ready")
            }),
            ("readinessDetails", 0, |p, _| {
                let migration = call(p.get(c"commanderMigration")?, c"snapshot", &[])?;
                fields(p, &[("commanderMigration", migration)])
            }),
        ],
    )?
    .raw())
}

#[napi]
pub fn host_server_core_ports(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(methods(
        L::new(&env, ports),
        &[
            ("eventLoopMetrics", 0, |p, _| {
                call(p.get(c"observability")?, c"eventLoopMetrics", &[])
            }),
            ("isStreamBusy", 1, |p, a| {
                call(p.get(c"chatStream")?, c"status", a)?.optional(c"busy")
            }),
        ],
    )?
    .raw())
}

#[napi]
pub fn host_migrate_legacy_memos(env: Env, ports: Unknown<'_>) -> Result<()> {
    let p = L::new(&env, ports);
    let done = call(p.get(c"memo")?, c"migrateLegacy", &[])?.get(c"done")?;
    let report = function(
        p.get(c"console")?,
        "reportMemoMigration",
        1,
        1,
        |logger, a| {
            let message = call(
                text(logger, "[memo] migration failed: ")?,
                c"concat",
                &[a[0].get(c"message")?],
            )?;
            call(logger, c"log", &[message])?;
            undef(logger)
        },
    )?;
    call(done, c"catch", &[report])?;
    Ok(())
}

#[napi]
pub fn host_provider_limit_stale_ms(env: Env, value: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, value);
    let value = p.explicit_number()?;
    if value == 0. || value.is_nan() {
        Ok(undef(p)?.raw())
    } else {
        Ok(num(p, value)?.raw())
    }
}

#[napi]
pub fn host_router_session_cwd(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(
        function(L::new(&env, ports), "resolveSessionCwd", 1, 1, |p, a| {
            let record = call(p.get(c"records")?, c"get", a)?;
            if record.truthy()? {
                p.get(c"cwdForSession")?.call_plain(&[record])
            } else {
                null(p)
            }
        })?
        .raw(),
    )
}

#[napi]
pub fn host_docs_session_directory(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(function(L::new(&env, ports), "resolveDir", 1, 1, |p, a| {
        let directories = p.get(c"directories")?;
        let get = directories.get(c"get")?;
        let record = call(p.get(c"records")?, c"get", a)?;
        let directory = get.call(directories, &[record.optional(c"dirId")?])?;
        fallback(directory.optional(c"path")?, V::Null)
    })?
    .raw())
}

#[napi]
pub fn host_wait_poll_command(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(function(L::new(&env, ports), "exec", 2, 2, |p, a| {
        let request = fields(p, &[("ports", p), ("cmd", a[0]), ("cwd", a[1])])?;
        let executor = function(request, "startWaitPollCommand", 1, 1, |request, a| {
            let p = request.get(c"ports")?;
            let source = p.get(c"childProcess")?.call_plain(&[])?;
            let options = fields(
                p,
                &[
                    ("cwd", request.get(c"cwd")?),
                    ("timeout", num(p, 20000.)?),
                    ("maxBuffer", num(p, 1048576.)?),
                    ("env", p.get(c"process")?.get(c"env")?),
                ],
            )?;
            let done = function(a[0], "waitPollFinished", 3, 3, |resolve, a| {
                let out = fallback(a[1], V::from(""))?;
                let stderr = fallback(a[2], V::from(""))?;
                let code = if a[0].truthy()? {
                    fallback(a[0].get(c"code")?, V::Number(1.))?
                } else {
                    num(resolve, 0.)?
                };
                resolve.call_plain(&[fields(
                    resolve,
                    &[("stdout", out), ("stderr", stderr), ("code", code)],
                )?])
            })?;
            call(source, c"exec", &[request.get(c"cmd")?, options, done])?;
            undef(p)
        })?;
        p.global()?.get(c"Promise")?.construct(&[executor])
    })?
    .raw())
}

#[napi]
pub fn host_provider_revision_resolver(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(function(
        L::new(&env, ports),
        "resolveProviderRevision",
        1,
        1,
        |p, a| {
            let attempt = a[0];
            let cli = attempt.get(c"cli")?;
            let id = attempt.get(c"providerId")?;
            let protocol = attempt.get(c"protocol")?;
            let model = attempt.get(c"model")?;
            let summary = if attempt.get(c"providerId")?.is_string("_default_")? {
                null(p)?
            } else {
                let router = p.get(c"router")?;
                let get_summary = router.get(c"getProviderSummary")?;
                get_summary.call(router, &[undef(p)?, attempt.get(c"providerId")?])?
            };
            p.get(c"createRevision")?.call_plain(&[fields(
                p,
                &[
                    ("cli", cli),
                    ("providerId", id),
                    ("protocol", protocol),
                    ("model", model),
                    ("summary", summary),
                ],
            )?])
        },
    )?
    .raw())
}

#[napi]
pub fn host_workspace_budgets(env: Env, environment: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, environment);
    let out = fields(p, &[])?;
    for (field, variable, default) in [
        (c"executionLimit", c"MULTICC_WORKSPACE_RUN_LIMIT", 64.),
        (c"residentLimit", c"MULTICC_WORKSPACE_RESIDENT_LIMIT", 128.),
        (c"restoreLimit", c"MULTICC_WORKSPACE_RESTORE_LIMIT", 2.),
        (
            c"staleUncertainMs",
            c"MULTICC_WORKSPACE_STALE_UNCERTAIN_MS",
            300000.,
        ),
        (
            c"stuckBlockedMs",
            c"MULTICC_WORKSPACE_STUCK_BLOCKED_MS",
            1800000.,
        ),
        (
            c"stuckSilenceMs",
            c"MULTICC_WORKSPACE_STUCK_SILENCE_MS",
            600000.,
        ),
    ] {
        let value = fallback(p.get(variable)?, V::Number(default))?.explicit_number()?;
        out.set(field, num(p, value)?)?;
    }
    Ok(out.raw())
}

#[napi]
pub fn host_workspace_state_ports(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(methods(
        p,
        &[
            ("getState", 1, |p, a| {
                call(p.get(c"chatSessions")?, c"get", a)
            }),
            ("streamBusy", 1, |p, a| {
                let status = call(p.get(c"chatStream")?, c"status", a)?;
                flag(p, status.optional(c"busy")?.truthy()?)
            }),
            ("closePersistent", 1, |p, a| {
                call(p.get(c"chatStream")?, c"closeAndWait", a)
            }),
            ("parkPersistent", 2, |p, a| {
                call(p.get(c"chatStream")?, c"parkWorkspace", a)
            }),
            ("claimPersistent", 3, |p, a| {
                call(p.get(c"chatStream")?, c"claimWorkspace", a)
            }),
            ("updateCwd", 2, |p, a| {
                let state = call(p.get(c"chatSessions")?, c"get", &a[..1])?;
                if state.truthy()? {
                    state.assign(c"cwd", a[1])?;
                }
                undef(p)
            }),
            ("hasBackground", 1, |p, a| {
                call(p.get(c"backgroundTasks")?, c"hasProcessBackgroundTasks", a)
            }),
            ("reapBackground", 2, |p, a| {
                call(p.get(c"backgroundTasks")?, c"reapSessionShadows", a)
            }),
            ("backgroundSilence", 1, |p, a| {
                call(p.get(c"backgroundTasks")?, c"backgroundSilenceMs", a)
            }),
            ("pendingInput", 1, |p, a| {
                call(p.get(c"input")?, c"pending", a)
            }),
            ("pendingInputAsync", 1, |p, a| {
                call(p.get(c"input")?, c"pendingAsync", a)
            }),
            ("log", 2, |p, a| call(p.get(c"logger")?, c"warn", a)),
        ],
    )?
    .raw())
}

#[napi]
pub fn host_air_current_task(env: Env, get_chat_state: Unknown<'_>) -> Result<sys::napi_value> {
    let lookup = L::new(&env, get_chat_state);
    Ok(function(lookup, "currentTaskId", 1, 1, |lookup, a| {
        lookup.call_plain(a)?.optional(c"_currentTaskId")
    })?
    .raw())
}

#[napi]
pub fn host_register_chat_admission(env: Env, ports: Unknown<'_>) -> Result<()> {
    let p = L::new(&env, ports);
    let listener = function(p, "", 3, 3, |p, a| {
        let pending = call(p.get(c"chatTurnEngine")?, c"admitChatWork", a)?;
        let context = fields(p, &[("logger", p.get(c"logger")?), ("id", a[0])])?;
        let report = function(context, "", 1, 1, |c, a| {
            let detail = fields(
                c,
                &[
                    ("sessionId", c.get(c"id")?),
                    ("error", a[0].get(c"message")?),
                ],
            )?;
            call(
                c.get(c"logger")?,
                c"error",
                &[text(c, "chat_work_admission_failed")?, detail],
            )?;
            undef(c)
        })?;
        call(pending, c"catch", &[report])?;
        undef(p)
    })?;
    call(p.get(c"bus")?, c"on", &[text(p, "chat:run")?, listener])?;
    Ok(())
}

#[napi]
pub fn host_orchestration_delivery_settings(
    env: Env,
    ports: Unknown<'_>,
) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let worker_interval = p.get(c"workerInterval")?.explicit_number()?;
    let worker_interval = if worker_interval == 0. || worker_interval.is_nan() {
        1000.
    } else {
        worker_interval.max(100.)
    };
    let held = function(
        p.get(c"chatStream")?,
        "heldForBackground",
        1,
        1,
        |stream, a| {
            let held =
                stream.catch(|| call(stream, c"heldTurn", a)?.optional(c"held")?.is_true())?;
            flag(stream, held.unwrap_or(false))
        },
    )?;
    Ok(fields(
        p,
        &[
            ("heldForBackground", held),
            ("workerIntervalMs", num(p, worker_interval)?),
        ],
    )?
    .raw())
}

#[napi]
pub fn host_task_graph_memory(env: Env, memory: Unknown<'_>) -> Result<sys::napi_value> {
    let memory = L::new(&env, memory);
    Ok(function(memory, "readTaskMemory", 2, 2, |memory, a| {
        let dir = call(memory, c"taskDir", a)?;
        if !dir.truthy()? {
            return text(memory, "");
        }
        let files = call(memory, c"listFiles", &[dir])?;
        let is_memory = function(memory, "", 1, 1, |memory, a| {
            flag(memory, a[0].get(c"name")?.is_string("MEMORY.md")?)
        })?;
        let file = call(files, c"find", &[is_memory])?;
        or(file.optional(c"content")?, text(memory, "")?)
    })?
    .raw())
}

#[napi]
pub fn host_default_task_runtime(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let available = function(p, "", 1, 1, |p, a| {
        let cli = a[0];
        if call(cli, c"endsWith", &[text(p, "-exp")?])?.truthy()? {
            return flag(p, false);
        }
        p.get(c"availability")?
            .call_plain(&[])?
            .get_key(cli)?
            .optional(c"available")
    })?;
    let ctx = fields(
        p,
        &[
            ("available", available),
            ("supported", p.get(c"supported")?),
        ],
    )?;
    Ok(function(ctx, "defaultTaskRuntime", 0, 0, |ctx, _| {
        let cli = call(ctx.get(c"supported")?, c"find", &[ctx.get(c"available")?])?;
        fields(ctx, &[("cli", or(cli, text(ctx, "claude")?)?)])
    })?
    .raw())
}

#[napi]
pub fn host_cli_available(env: Env, availability: Unknown<'_>) -> Result<sys::napi_value> {
    let availability = L::new(&env, availability);
    Ok(function(availability, "isCliAvailable", 1, 1, |lookup, a| {
        let summary = lookup.call_plain(&[])?;
        flag(
            lookup,
            summary.get_key(a[0])?.optional(c"available")?.truthy()?,
        )
    })?
    .raw())
}

#[napi]
pub fn host_session_recovery_ports(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let api = fields(p, &[])?;
    for (name, method) in [
        ("getSessionRecoveryState", c"recoveryState"),
        ("getSessionRecoveryFacts", c"recoveryFacts"),
        ("getSessionRecoveryStateAsync", c"recoveryStateAsync"),
    ] {
        let callback = function(p, name, 1, 1, move |p, a| {
            call(p.get(c"getWork")?.call_plain(&[])?, method, a)
        })?;
        api.define_key(text(p, name)?, callback)?;
    }
    let ensure = function(p, "ensureSessionWorkState", 1, 1, |p, a| {
        call(p.get(c"input")?, c"pendingAsync", a)
    })?;
    api.define_key(text(p, "ensureSessionWorkState")?, ensure)?;
    Ok(api.raw())
}

#[napi]
pub fn host_session_work_callbacks(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let terminal = function(p, "onTerminalWork", 2, 2, |p, a| {
        let admission = p.get(c"getAdmission")?.call_plain(&[])?;
        if !admission.nullish()? {
            call(admission, c"settled", a)?;
        }
        let hibernation = p.get(c"getHibernation")?.call_plain(&[])?;
        let job = if hibernation.nullish()? {
            undef(p)?
        } else {
            call(hibernation, c"touchTerminal", a)?
        };
        let ctx = fields(p, &[("logger", p.get(c"logger")?), ("sessionId", a[0])])?;
        recover(job, ctx, |ctx, a| {
            let error = a[0];
            let code = or(error.optional(c"code")?, text(ctx, "")?)?;
            let code = if matches(string(code)?, "^[A-Za-z][A-Za-z0-9_.-]{0,79}$")? {
                error.get(c"code")?
            } else {
                text(ctx, "persistence_failed")?
            };
            let fields = fields(
                ctx,
                &[("sessionId", ctx.get(c"sessionId")?), ("code", code)],
            )?;
            call(
                ctx.get(c"logger")?,
                c"warn",
                &[
                    text(ctx, "session_hibernation_terminal_touch_failed")?,
                    fields,
                ],
            )?;
            undef(ctx)
        })?;
        undef(p)
    })?;
    let cancel = function(
        p.get(c"preparation")?,
        "cancelPreparation",
        2,
        2,
        |preparation, a| {
            let snapshot = call(preparation, c"snapshot", &[a[0]])?;
            if snapshot.get(c"phase")?.is_string("preparing")?
                && snapshot.get(c"turnId")?.truthy()?
            {
                call(
                    preparation,
                    c"abortPreparation",
                    &[a[0], snapshot.get(c"turnId")?, a[1]],
                )?;
            }
            undef(preparation)
        },
    )?;
    let api = fields(
        p,
        &[("onTerminalWork", terminal), ("cancelPreparation", cancel)],
    )?;
    api.spread_from(methods(
        p,
        &[
            ("getTurnLiveness", 1, |p, a| {
                call(p.get(c"liveness")?, c"ownership", a)
            }),
            ("onTaskBoardQueueEvent", 1, |p, a| {
                call(p.get(c"taskBoard")?, c"onQueueEvent", a)
            }),
            ("onWorkspaceQueueStatus", 2, |p, a| {
                call(p.get(c"workspace")?, c"setQueueStatus", a)
            }),
            ("reconcileTaskProjection", 2, |p, a| {
                call(p.get(c"taskBoard")?, c"reconcileRunState", a)
            }),
            ("cancelSessionClassifyJobs", 1, |p, a| {
                call(p.get(c"auxQueue")?, c"cancelClassifyFor", a)
            }),
            ("stopBackgroundForInsert", 1, |p, a| {
                call(
                    p.get(c"getBackgroundTasks")?.call_plain(&[])?,
                    c"stopForInsert",
                    a,
                )
            }),
        ],
    )?)?;
    Ok(api.raw())
}

#[napi]
pub fn host_task_publication(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(function(p, "onIntegrationPublished", 1, 1, |p, a| {
        let receipt = a[0];
        let session = receipt.get(c"sessionId")?;
        let task = receipt.get(c"taskId")?;
        let base = receipt.get(c"baseRef")?;
        let operation = receipt.get(c"operationId")?;
        if !session.truthy()? || !task.truthy()? {
            return undef(p);
        }
        let records = p.get(c"records")?;
        let directory = || call(records, c"get", &[session])?.optional(c"dirId");
        let dir = directory()?;
        let message = cat(
            p,
            &[
                text(p, "交付记录：代码已合入 ")?,
                base,
                text(p, "（")?,
                slice(string(operation)?, 0., Some(24.))?,
                text(p, "）")?,
            ],
        )?;
        call(
            p.get(c"distiller")?,
            c"record",
            &[fields(
                p,
                &[
                    ("dirId", dir),
                    ("taskId", task),
                    ("text", message),
                    ("tag", text(p, "交付")?),
                ],
            )?],
        )?;
        if p.get(c"env")?
            .get(c"MULTICC_TASK_WORKTREE_AUTOCLEANUP")?
            .is_string("0")?
        {
            return undef(p);
        }
        let board = p.get(c"getTaskBoard")?.call_plain(&[])?;
        let worktree = board.optional(c"taskWorktree")?;
        if !worktree.optional(c"cleanupWorktree")?.truthy()? {
            return undef(p);
        }
        let api = p.get(c"getTaskWorktree")?.call_plain(&[])?;
        let dir = call(p.get(c"directories")?, c"get", &[directory()?])?;
        let job = call(
            api,
            c"cleanupAfterPublication",
            &[fields(
                p,
                &[
                    ("repoActor", p.get(c"repoActor")?),
                    ("dirPath", dir.optional(c"path")?),
                    ("taskId", task),
                    ("cleanup", worktree.get(c"cleanupWorktree")?),
                ],
            )?],
        )?;
        let logger = fields(p, &[("logger", p.get(c"logger")?), ("taskId", task)])?;
        let recorded = then(job, logger, |p, a| {
            if a[0].optional(c"removed")?.truthy()? {
                call(
                    p.get(c"logger")?,
                    c"info",
                    &[
                        text(p, "task_worktree_autocleanup")?,
                        fields(p, &[("taskId", p.get(c"taskId")?)])?,
                    ],
                )?;
            }
            undef(p)
        })?;
        recover(recorded, logger, |p, a| {
            let detail = fields(
                p,
                &[
                    ("taskId", p.get(c"taskId")?),
                    ("code", or(a[0].optional(c"code")?, text(p, "failed")?)?),
                ],
            )?;
            call(
                p.get(c"logger")?,
                c"warn",
                &[text(p, "task_worktree_autocleanup_failed")?, detail],
            )?;
            undef(p)
        })?;
        undef(p)
    })?
    .raw())
}

#[napi]
pub fn host_delivery_preparation(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let locked = function(p, "isDeliveryLocked", 1, 1, |p, a| {
        let record = call(p.get(c"records")?, c"get", a)?;
        if !record.optional(c"taskBoundTaskId")?.truthy()? {
            return flag(p, false);
        }
        let hibernation = p.get(c"getHibernation")?.call_plain(&[])?;
        let lock = hibernation.optional(c"isLocked")?;
        if lock.nullish()? {
            return flag(p, false);
        }
        let workspace = call(p.get(c"taskShell")?, c"workspaceGroup", a)?;
        flag(p, lock.call(hibernation, &[workspace])?.truthy()?)
    })?;
    let before = function(p, "beforeDeliver", 1, 1, |p, a| {
        async_result(p, || {
            let pending = call(p.get(c"chatTurn")?, c"prepareQueuedTurn", a)?;
            let ctx = fields(
                p,
                &[
                    ("getAdmission", p.get(c"getAdmission")?),
                    ("descriptor", a[0]),
                ],
            )?;
            then(pending, ctx, |ctx, _| {
                call(
                    ctx.get(c"getAdmission")?.call_plain(&[])?,
                    c"beforeDeliver",
                    &[ctx.get(c"descriptor")?],
                )
            })
        })
    })?;
    let api = fields(
        p,
        &[("isDeliveryLocked", locked), ("beforeDeliver", before)],
    )?;
    api.spread_from(methods(
        p,
        &[
            ("noteBlockedDelivery", 1, |p, a| {
                let admission = p.get(c"getAdmission")?.call_plain(&[])?;
                if admission.nullish()? {
                    undef(p)
                } else {
                    call(admission, c"noteBlockedDelivery", a)
                }
            }),
            ("deliveryGroup", 1, |p, a| {
                call(p.get(c"taskShell")?, c"workspaceGroup", a)
            }),
        ],
    )?)?;
    Ok(api.raw())
}

#[napi]
pub fn host_turn_heartbeat(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(function(p, "onHeartbeat", 1, 1, |p, a| {
        let event = a[0];
        let session = event.get(c"sessionId")?;
        let turn = event.get(c"turnId")?;
        let active = call(p.get(c"chatSessions")?, c"get", &[session])?;
        if !active.truthy()?
            || !active.get(c"isStreaming")?.truthy()?
            || !active
                .get(c"_activeTurn")?
                .optional(c"turnId")?
                .equals(turn)?
        {
            p.get(c"stop")?.call_plain(&[session, turn])?;
            return undef(p);
        }
        let metrics = p.get(c"metrics")?;
        call(
            metrics,
            c"inc",
            &[text(p, "multicc_chat_progress_heartbeats_total")?],
        )?;
        let seconds = num(p, event.get(c"silentMs")?.explicit_number()? / 1000.)?;
        let rounded = call(p.global()?.get(c"Math")?, c"round", &[seconds])?;
        call(
            metrics,
            c"set",
            &[text(p, "multicc_chat_silent_turn_seconds")?, rounded],
        )?;
        call(
            p.get(c"logger")?,
            c"info",
            &[text(p, "chat_progress_heartbeat")?, event],
        )?;
        let phase = event.get(c"phase")?;
        let outward = fields(p, &[])?;
        outward.spread_from(event)?;
        outward.delete(c"phase")?;
        outward.define_key(text(p, "type")?, text(p, "progress_heartbeat")?)?;
        outward.define_key(text(p, "heartbeatPhase")?, phase)?;
        p.get(c"chatBroadcast")?.call_plain(&[session, outward])?;
        undef(p)
    })?
    .raw())
}

#[napi]
pub fn host_mark_migrated_sessions(
    env: Env,
    state: Unknown<'_>,
    records: Unknown<'_>,
) -> Result<()> {
    let records = L::new(&env, records);
    if records.get(c"loadMigrated")?.truthy()? {
        L::new(&env, state).assign(c"needsSave", flag(records, true)?)?;
    }
    Ok(())
}

#[napi]
pub fn host_normalize_boot_sessions(env: Env, ports: Unknown<'_>) -> Result<()> {
    let p = L::new(&env, ports);
    let records = p.get(c"records")?;
    let state = p.get(c"state")?;
    let iterator = call(records, c"values", &[])?;
    IteratorRecord::open(iterator, c"session values are not iterable", || {
        p.global()?.get(c"Symbol")?.get(c"iterator")
    })?
    .for_each(|session| {
        let official = p
            .get(c"normalizeOfficialSessionReferences")?
            .call_plain(&[session, p.get(c"normalizeOfficialProviderId")?])?;
        if official.truthy()? {
            state.assign(c"needsSave", flag(p, true)?)?;
        }
        if p.get(c"ensureCliStates")?
            .call_plain(&[session])?
            .truthy()?
        {
            state.assign(c"needsSave", flag(p, true)?)?;
        }
        Ok(())
    })
}

fn ignore_rejection<'a>(p: L<'a>, pending: L<'a>) -> Result<L<'a>> {
    call(
        pending,
        c"catch",
        &[function(p, "ignoreFailure", 0, 0, |p, _| undef(p))?],
    )?;
    undef(p)
}

fn proxy_usage<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let event = a[0];
    let tagged = call(p.get(c"attemptRuntime")?, c"attributeProxyUsage", &[event])?;
    let recorded = if tagged.get(c"routeAttribution")?.is_string("exact")?
        || tagged.get(c"producerBound")?.is_true()?
    {
        true
    } else {
        let kind = event.get(c"roleKind")?;
        let role = if kind.truthy()? {
            kind
        } else {
            fallback(event.get(c"role")?, V::from("main"))?
        };
        !call(string(role)?, c"toLowerCase", &[])?.is_string("main")?
    };
    if recorded {
        p.get(c"recordUsageObserved")?.call_plain(&[tagged])?;
    }
    undef(p)
}

fn proxy_outcome<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let event = a[0];
    let outcome = call(p.get(c"attemptRuntime")?, c"observeProxyOutcome", &[event])?;
    p.get(c"recoverModelTimeout")?.call_plain(&[fields(
        p,
        &[
            ("event", event),
            ("outcome", outcome),
            ("chatSessions", p.get(c"chatSessions")?),
            ("chatStream", p.get(c"getChatStream")?.call_plain(&[])?),
        ],
    )?])?;
    if !outcome.get(c"accepted")?.truthy()? {
        return undef(p);
    }
    let failure = outcome.get(c"failure")?;
    if !failure.optional(c"httpStatus")?.is_number(429.)? {
        return undef(p);
    }
    let info = fields(
        p,
        &[
            ("sessionId", event.get(c"sessionId")?),
            ("providerId", failure.get(c"providerId")?),
            ("category", text(p, "rate_limit")?),
            ("httpStatus", num(p, 429.)?),
            ("rejection", failure.get(c"rejection")?),
        ],
    )?;
    let pending = call(p.get(c"limitRecorder")?, c"recordProviderFailure", &[info])?;
    ignore_rejection(p, resolved(pending)?)
}

fn proxy_activity<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let event = a[0];
    let bound = call(p.get(c"attemptRuntime")?, c"onProxyActivity", &[event])?;
    if bound.truthy()? {
        let projected = fields(p, &[])?;
        projected.spread_from(event)?;
        projected.define_key(text(p, "sessionId")?, bound.get(c"sessionId")?)?;
        call(
            p.get(c"livenessRuntime")?,
            c"recordProxyActivity",
            &[projected],
        )?;
    }
    undef(p)
}

#[napi]
pub fn host_proxy_event_ports(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(methods(
        p,
        &[
            ("onUsageObserved", 1, proxy_usage),
            ("onProxyOutcome", 1, proxy_outcome),
            ("onActivity", 1, proxy_activity),
        ],
    )?
    .raw())
}

fn register_history<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let value = a[0];
    if value.truthy()? && value.get(c"ok")?.truthy()? && value.get(c"id")?.truthy()? {
        let history = p.get(c"getHistoryRuntime")?.call_plain(&[])?;
        if history.truthy()? {
            call(history, c"registerSession", &[value.get(c"id")?])?;
        }
    }
    Ok(value)
}

#[napi]
pub fn host_session_record_creator(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(function(p, "createSessionRecord", 1, 1, |p, a| {
        let record_options = p.get(c"recordOptions")?;
        let create = if record_options.undefined()? {
            p.get(c"getCreate")?.call_plain(&[])?
        } else {
            let routes = p.get(c"getProviderRoutes")?.call_plain(&[])?;
            let options = spread(record_options)?;
            options.set(c"providerDefaults", routes.get(c"providerDefaults")?)?;
            options.set(c"validProviderId", routes.get(c"validProviderId")?)?;
            let value = crate::session_create_record::session_create_record_factory(
                crate::host_methods::env(p),
                crate::host_methods::arg(options)?,
                crate::host_methods::arg(p.get(c"path")?)?,
            )?;
            L::from_raw(p.env(), value)
        };
        let mut input = a[0];
        if object(input)? && !input.get(c"cli")?.nullish()? {
            let normalized = fields(p, &[])?;
            normalized.spread_from(input)?;
            let cli = p.get(c"canonicalCli")?.call_plain(&[input.get(c"cli")?])?;
            normalized.define_key(text(p, "cli")?, cli)?;
            input = normalized;
        }
        let created = create.call_plain(&[input])?;
        if created.truthy()? && callable(created.get(c"then")?)? {
            call(
                created,
                c"then",
                &[function(p, "registerHistory", 1, 1, register_history)?],
            )
        } else {
            register_history(p, &mut [created])
        }
    })?
    .raw())
}

#[napi]
pub fn host_session_provider_config_ports(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(methods(
        p,
        &[
            ("getProviderDefaults", 0, |p, _| {
                p.get(c"getProviderRoutes")?
                    .call_plain(&[])?
                    .get(c"providerDefaults")
            }),
            ("validProviderId", 2, |p, a| {
                p.get(c"getProviderRoutes")?
                    .call_plain(&[])?
                    .get(c"validProviderId")?
                    .call_plain(a)
            }),
            ("getProviders", 0, |p, _| p.get(c"providers")),
        ],
    )?
    .raw())
}

#[napi]
pub fn host_auto_cli_switch_ports(env: Env, lookup: Unknown<'_>) -> Result<sys::napi_value> {
    let lookup = L::new(&env, lookup);
    let out = fields(lookup, &[])?;
    for (name, key, arity) in [
        ("planAutoCliSwitch", c"planTurnAsync", 1),
        ("pendingAutoCliSwitch", c"pendingCliSwitch", 2),
        ("clearAutoProviderSession", c"clearSession", 1),
    ] {
        out.define_key(
            text(lookup, name)?,
            function(lookup, name, arity, arity, move |lookup, a| {
                let owner = lookup.call_plain(&[])?.get(c"autoProviderRuntime")?;
                call(owner, key, a)
            })?,
        )?;
    }
    Ok(out.raw())
}

#[napi]
pub fn host_session_profile_ports(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(methods(
        p,
        &[
            ("getChatState", 1, |p, a| {
                call(p.get(c"chatSessions")?, c"get", a)
            }),
            ("mergeHistory", 3, |p, a| {
                call(
                    p.get(c"getHistoryRuntime")?.call_plain(&[])?,
                    c"mergeHistory",
                    a,
                )
            }),
            ("getCliSwitchGitSnapshot", 0, |p, _| {
                p.get(c"cliSwitchGitSnapshot")
            }),
        ],
    )?
    .raw())
}

#[napi]
pub fn host_chat_broadcast(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(function(p, "chatBroadcast", 2, 2, |p, a| {
        let errors = p.get(c"getChatErrors")?.call_plain(&[])?;
        let annotate = errors.get(c"annotate")?;
        let payload = p.get(c"scopeHostProviderEvent")?.call_plain(&[a[1]])?;
        let payload = annotate.call(errors, &[a[0], payload])?;
        call(p.get(c"turnEventJournal")?, c"note", &[a[0], payload])?;
        call(
            p.get(c"bus")?,
            c"emit",
            &[text(p, "chat:stream-progress")?, a[0], payload],
        )?;
        call(
            p.get(c"getTaskContextHost")?.call_plain(&[])?,
            c"broadcast",
            &[a[0], payload],
        )?;
        undef(p)
    })?
    .raw())
}

fn receipt<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let op = a[0];
    let spec = op.optional(c"spec")?;
    let master = spec.optional(c"remoteMasterMachineId")?;
    if !master.truthy()? {
        return undef(p);
    }
    let payload = fields(
        p,
        &[
            ("operationId", op.get(c"id")?),
            ("status", op.get(c"status")?),
            ("terminal", flag(p, true)?),
            ("result", {
                let result = op.get(c"result")?;
                if result.truthy()? && object(result)? {
                    result
                } else {
                    fields(p, &[])?
                }
            }),
            ("lastError", fallback(op.get(c"lastError")?, V::Null)?),
            (
                "settle",
                call(
                    p.global()?,
                    c"Number",
                    &[fallback(op.get(c"resultSettles")?, V::Number(1.))?],
                )?,
            ),
            ("resettle", flag(p, a[1].optional(c"resettle")?.is_true()?)?),
            (
                "targetSessionId",
                fallback(spec.get(c"targetId")?, V::Null)?,
            ),
            (
                "targetLabel",
                fallback(spec.get(c"targetLabel")?, V::from(""))?,
            ),
            ("executionSessionId", {
                let execution = spec.get(c"chatId")?;
                if execution.truthy()? {
                    execution
                } else {
                    fallback(spec.get(c"targetId")?, V::Null)?
                }
            }),
            ("taskId", fallback(spec.get(c"taskId")?, V::Null)?),
            ("completedAt", {
                let completed = op.get(c"completedAt")?;
                if completed.truthy()? {
                    completed
                } else {
                    let updated = op.get(c"updatedAt")?;
                    if updated.truthy()? {
                        updated
                    } else {
                        call(p.global()?.get(c"Date")?, c"now", &[])?
                    }
                }
            }),
        ],
    )?;
    p.call_plain(&[fields(
        p,
        &[
            ("masterMachineId", master),
            ("event", text(p, "receipt")?),
            ("payload", payload),
        ],
    )?])?;
    undef(p)
}

#[napi]
pub fn host_remote_dispatch_receipt(env: Env, notify: Unknown<'_>) -> Result<sys::napi_value> {
    let notify = L::new(&env, notify);
    Ok(function(notify, "onRemoteDispatchSettled", 2, 2, receipt)?.raw())
}

#[napi]
pub fn host_remote_event_notifier(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(
        function(L::new(&env, ports), "notifyRemoteEvent", 1, 1, |p, a| {
            let event = a[0];
            if event.optional(c"masterMachineId")?.truthy()? {
                let gateway = p.get(c"gateway")?;
                let port = p.get(c"getPort")?.call_plain(&[])?;
                let pending = call(gateway, c"notifyCrossMachineEvent", &[event, port])?;
                let ignore = function(p, "", 0, 0, |p, _| undef(p))?;
                call(pending, c"catch", &[ignore])?;
            }
            undef(p)
        })?
        .raw(),
    )
}

#[napi]
pub fn host_scheduler_events(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(function(p, "onSchedulerEvent", 1, 1, |p, a| {
        let event = a[0];
        if event.optional(c"type")?.is_string("queued_edited")?
            && event.get(c"receiptId")?.truthy()?
            && event.get(c"message")?.kind()? == sys::ValueType::napi_string
        {
            p.catch(|| {
                p.get(c"updateReceiptText")?.call_plain(&[
                    event.get(c"sessionId")?,
                    event.get(c"receiptId")?,
                    event.get(c"message")?,
                ])
            })?;
        }
        p.get(c"onSchedulerEvent")?.call_plain(&[event])?;
        undef(p)
    })?
    .raw())
}

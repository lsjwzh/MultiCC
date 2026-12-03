use crate::event_push_ports::util::*;
use crate::host_methods::variadic_method;
use napi_derive::napi;

#[napi]
pub fn host_shutdown_status(env: Env, auth: Unknown<'_>) -> Result<sys::napi_value> {
    let auth = L::new(&env, auth);
    Ok(function(auth, "getShuttingDown", 0, 0, |auth, _| {
        call(auth, c"shuttingDown", &[])
    })?
    .raw())
}

#[napi]
pub fn host_push_monitor_cleanup(env: Env, lookup: Unknown<'_>) -> Result<sys::napi_value> {
    let lookup = L::new(&env, lookup);
    Ok(function(lookup, "cleanupPushMonitor", 1, 1, |lookup, a| {
        call(lookup.call_plain(&[])?, c"cleanup", a)
    })?
    .raw())
}

#[napi]
pub fn host_session_delivery_ports(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(methods(
        p,
        &[
            ("admit", 3, |p, a| {
                call(
                    p.get(c"getChatTurnEngine")?.call_plain(&[])?,
                    c"admitChatWork",
                    a,
                )
            }),
            ("log", 1, |p, a| {
                call(
                    p.get(c"console")?,
                    c"log",
                    &[text(p, "[multicc/delivery]")?, a[0]],
                )
            }),
        ],
    )?
    .raw())
}

#[napi]
pub fn host_fleet_directory_ports(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let visible = function(p, "isFleetSession", 1, 1, |p, a| {
        flag(p, !a[0].get(c"type")?.is_string("aux")?)
    })?;
    let state = fields(p, &[("ports", p), ("visible", visible)])?;
    Ok(methods(
        state,
        &[
            ("getDirectory", 1, |s, a| {
                call(s.get(c"ports")?.get(c"directories")?, c"get", a)
            }),
            ("listSessions", 1, |s, a| {
                let records = s.get(c"ports")?.get(c"records")?;
                let sessions = call(records, c"listByDir", a)?;
                call(sessions, c"filter", &[s.get(c"visible")?])
            }),
        ],
    )?
    .raw())
}

#[napi]
pub fn host_configuration_ports(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let attribution = methods(
        p.get(c"getTaskShellHost")?,
        &[
            ("get", 0, |get_shell, _| {
                let settings = call(get_shell.call_plain(&[])?, c"attributionSettings", &[])?;
                call(settings, c"getMode", &[])
            }),
            ("set", 1, |get_shell, a| {
                let settings = call(get_shell.call_plain(&[])?, c"attributionSettings", &[])?;
                call(settings, c"setMode", a)
            }),
        ],
    )?;
    let readers = methods(
        p,
        &[
            ("getAccessToken", 0, |p, _| {
                call(p.get(c"authSecurity")?, c"accessToken", &[])
            }),
            ("getAllowRemote", 0, |p, _| {
                p.get(c"networkPolicy")?.get(c"allowRemote")
            }),
        ],
    )?;
    readers.set(c"taskAttributionMode", attribution)?;
    Ok(readers.raw())
}

#[napi]
pub fn host_seed_commander(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(function(p, "seedCommander", 1, 1, |p, a| {
        let memory = p.get(c"getFolderMemory")?.call_plain(&[])?;
        call(memory, c"ensureShared", &[a[0].get(c"id")?])?;
        p.get(c"seed")?.call_plain(a)
    })?
    .raw())
}

#[napi]
pub fn host_provider_dispatcher_rotation(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(function(p, "onTransportRotate", 1, 1, |p, a| {
        call(
            p.get(c"metrics")?,
            c"inc",
            &[text(p, "multicc_provider_dispatcher_rotations_total")?],
        )?;
        call(
            p.get(c"logger")?,
            c"warn",
            &[text(p, "provider_dispatcher_rotated")?, a[0]],
        )?;
        undef(p)
    })?
    .raw())
}

#[napi]
pub fn host_retire_legacy_default_cli(env: Env, ports: Unknown<'_>) -> Result<()> {
    let p = L::new(&env, ports);
    let config = p.get(c"readEnvFile")?.call_plain(&[])?;
    if !config.get(c"DEFAULT_CLI")?.undefined()? {
        p.get(c"writeEnvFile")?
            .call_plain(&[fields(p, &[("DEFAULT_CLI", null(p)?)])?])?;
    }
    p.get(c"env")?.delete(c"DEFAULT_CLI")?;
    Ok(())
}

#[napi]
pub fn host_attribution_broadcaster(env: Env, broadcast: Unknown<'_>) -> Result<sys::napi_value> {
    let broadcast = L::new(&env, broadcast);
    Ok(
        function(broadcast, "onAttributionChanged", 2, 2, |broadcast, a| {
            let detail = a[1];
            let data = if object(detail)? && detail.truthy()? {
                spread(detail)?
            } else {
                obj(broadcast)?
            };
            data.define_key(
                text(broadcast, "type")?,
                text(broadcast, "task_attribution_updated")?,
            )?;
            broadcast.call_plain(&[a[0], data])
        })?
        .raw(),
    )
}

#[napi]
pub fn host_task_shell_notifications(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(crate::host_api::methods(
        p,
        &[
            ("onStateTargetChanged", 1, |p, a| {
                call(p.get(c"workspace")?, c"publishSessionView", a)
            }),
            ("onSeparationChanged", 1, |p, a| {
                let event = fields(p, &[("type", text(p, "task_separation_updated")?)])?;
                p.get(c"broadcast")?.call_plain(&[a[0], event])
            }),
        ],
    )?
    .raw())
}

#[napi]
pub fn host_commandcode_login_status(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(function(p, "getStatus", 0, 0, |p, _| {
        let env = spread(p.get(c"env")?)?;
        let options = fields(p, &[("source", text(p, "commandcode_login")?)])?;
        call(p.get(c"vault")?, c"applyEnvOverlay", &[env, options])?;
        p.get(c"readLogin")?
            .call_plain(&[fields(p, &[("env", env)])?])
    })?
    .raw())
}

#[napi]
pub fn host_usage_commit_broadcaster(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(function(p, "afterUsageCommit", 2, 2, |p, a| {
        p.get(c"providerStats")?.call_plain(a)?;
        p.get(c"roleStats")?.call_plain(&a[..1])?;
        undef(p)
    })?
    .raw())
}

#[napi]
pub fn host_chat_post_turn_ports(env: Env, deps: Unknown<'_>) -> Result<sys::napi_value> {
    let deps = L::new(&env, deps);
    let ports = methods(
        deps,
        &[
            ("roleUsageSnapshot", 1, |p, a| {
                call(p.get(c"roles")?, c"snapshot", a)
            }),
            ("logSuppressed", 1, |p, a| {
                call(
                    p.get(c"logger")?,
                    c"info",
                    &[text(p, "chat_post_turn_suppressed")?, a[0]],
                )
            }),
        ],
    )?;
    let bus = deps.get(c"bus")?;
    for (name, event) in [
        ("emitTurnComplete", "chat:turn-complete"),
        ("emitDispatchComplete", "chat:dispatch-complete"),
    ] {
        let emit = function(bus, name, 3, 3, move |bus, a| {
            call(bus, c"emit", &[text(bus, event)?, a[0], a[1], a[2]])
        })?;
        ports.define_key(text(deps, name)?, emit)?;
    }
    let gateway = variadic_method(&env, bus, "emitGatewayComplete", 0, |bus, a| {
        let mut args = Vec::with_capacity(a.len() + 1);
        args.push(text(bus, "chat:gateway-turn-complete")?);
        args.extend_from_slice(a);
        call(bus, c"emit", &args)
    })?;
    ports.set(c"emitGatewayComplete", gateway)?;
    Ok(ports.raw())
}

#[napi]
pub fn host_dispatch_progress_ports(env: Env, deps: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(methods(
        L::new(&env, deps),
        &[
            ("cliOf", 1, |p, a| {
                let record = p.get(c"getRecord")?.call_plain(a)?;
                or(record.optional(c"cli")?, text(p, "")?)
            }),
            ("activeTurnOf", 1, |p, a| {
                p.get(c"getChatState")?
                    .call_plain(a)?
                    .optional(c"_activeTurn")
            }),
        ],
    )?
    .raw())
}

#[napi]
pub fn host_production_question_ports(env: Env, deps: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(methods(
        L::new(&env, deps),
        &[
            ("getStore", 0, |p, _| {
                p.get(c"getRuntime")?.call_plain(&[])?.optional(c"store")
            }),
            ("getState", 1, |p, a| {
                let record = p.get(c"getRecord")?.call_plain(a)?;
                p.get(c"getTaskState")?.call_plain(&[record])
            }),
            ("log", 1, |p, a| call(p.get(c"console")?, c"log", a)),
        ],
    )?
    .raw())
}

#[napi]
pub fn host_unattended_delivery(env: Env, delivery: Unknown<'_>) -> Result<sys::napi_value> {
    let delivery = L::new(&env, delivery);
    Ok(function(delivery, "deliverInjection", 3, 3, |delivery, a| {
        let options = spread(a[2])?;
        options.define_key(text(delivery, "unattendedSystem")?, flag(delivery, true)?)?;
        call(delivery, c"deliverSystem", &[a[0], a[1], options])
    })?
    .raw())
}

#[napi]
pub fn host_held_turn_ports(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(methods(
        L::new(&env, ports),
        &[
            ("isRunActive", 1, |p, a| {
                call(p.get(c"getWork")?.call_plain(&[])?, c"isRunActive", a)
            }),
            ("activeTurnId", 1, |p, a| {
                let state = p.get(c"getChatState")?.call_plain(a)?;
                or(
                    state.optional(c"_activeTurn")?.optional(c"turnId")?,
                    null(p)?,
                )
            }),
            ("log", 1, |p, a| {
                call(
                    p.get(c"console")?,
                    c"log",
                    &[text(p, "[multicc/held-turn]")?, a[0]],
                )
            }),
        ],
    )?
    .raw())
}

#[napi]
pub fn host_watchdog_ports(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(methods(
        L::new(&env, ports),
        &[
            ("listRecords", 0, |p, _| {
                call(p.get(c"records")?, c"entries", &[])
            }),
            ("getStreamStatus", 1, |p, a| {
                call(p.get(c"chatStream")?, c"status", a)
            }),
            ("getPreparation", 1, |p, a| {
                call(p.get(c"preparation")?, c"snapshot", a)
            }),
            ("getSchedulerStatus", 1, |p, a| {
                let runtime = p.get(c"getOrchestrationRuntime")?.call_plain(&[])?;
                call(runtime.get(c"sessionScheduler")?, c"status", a)
            }),
            ("cancelTurn", 2, |p, a| {
                call(p.get(c"getWork")?.call_plain(&[])?, c"cancelActiveTurn", a)
            }),
            ("settleRecoveredQuestion", 1, |p, a| {
                call(
                    p.get(c"getWork")?.call_plain(&[])?,
                    c"settleRecoveredQuestion",
                    a,
                )
            }),
            ("assessLiveness", 1, |p, a| {
                call(p.get(c"liveness")?, c"assess", a)
            }),
            ("getTurnStatus", 1, |p, a| {
                call(p.get(c"heartbeat")?, c"status", a)
            }),
        ],
    )?
    .raw())
}

#[napi]
pub fn host_wait_runtime_ports(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(methods(
        L::new(&env, ports),
        &[
            ("hasExplicitWait", 1, |p, a| {
                call(p.get(c"getRuntime")?.call_plain(&[])?, c"hasPending", a)
            }),
            ("log", 1, |p, a| {
                call(
                    p.get(c"console")?,
                    c"log",
                    &[text(p, "[multicc/wait]")?, a[0]],
                )
            }),
        ],
    )?
    .raw())
}

#[napi]
pub fn host_unattended_queue_ports(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let withdraw = function(p, "withdrawQueued", 2, 2, |p, a| {
        let runtime = p.get(c"getSchedulerRuntime")?.call_plain(&[])?;
        if !runtime.truthy()? {
            return fields(
                p,
                &[
                    ("ok", flag(p, false)?),
                    ("code", text(p, "scheduler_unavailable")?),
                ],
            );
        }
        let options = fields(
            p,
            &[
                ("actor", text(p, "unattended")?),
                ("reason", text(p, "paused")?),
            ],
        )?;
        call(
            runtime.get(c"sessionScheduler")?,
            c"cancelQueued",
            &[a[0], a[1], options],
        )
    })?;
    let status = function(p, "getSchedulerStatus", 1, 1, |p, a| {
        let runtime = p.get(c"getSchedulerRuntime")?.call_plain(&[])?;
        if runtime.truthy()? {
            call(runtime.get(c"sessionScheduler")?, c"status", a)
        } else {
            null(p)
        }
    })?;
    let run_active = function(p, "isRunActive", 1, 1, |p, a| {
        let host = p.get(c"getWorkHost")?.call_plain(&[])?;
        flag(
            p,
            !host.nullish()? && call(host, c"isRunActive", a)?.is_true()?,
        )
    })?;
    let queued = function(p, "hasQueuedDeliveries", 1, 1, |p, a| {
        let host = p.get(c"getWorkHost")?.call_plain(&[])?;
        if host.truthy()? {
            call(host, c"hasQueuedDeliveries", a)
        } else {
            flag(p, false)
        }
    })?;
    let retry = function(p, "getRetryNotBefore", 1, 1, |p, a| {
        async_result(p, || {
            let session = call(p.get(c"records")?, c"get", a)?;
            if !session.truthy()? {
                return null(p);
            }
            let pending = p.catch(|| {
                let turn = p.get(c"getTurn")?.call_plain(&[])?;
                call(
                    turn.get(c"autoProviderRuntime")?,
                    c"retryNotBeforeAsync",
                    &[session],
                )
            })?;
            match pending {
                Some(job) => recover(job, p, |p, _| null(p)),
                None => null(p),
            }
        })
    })?;
    Ok(fields(
        p,
        &[
            ("withdrawQueued", withdraw),
            ("getSchedulerStatus", status),
            ("isRunActive", run_active),
            ("hasQueuedDeliveries", queued),
            ("getRetryNotBefore", retry),
        ],
    )?
    .raw())
}

#[napi]
pub fn host_start_orphan_scanner(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(function(p, "startOrphanScanner", 0, 0, |p, _| {
        let task_paths = function(p, "listTaskWorktreePaths", 0, 0, |p, _| {
            let board = p.get(c"getTaskBoard")?.call_plain(&[])?;
            let get_board = board.optional(c"getBoard")?;
            let jobs = if get_board.nullish()? {
                undef(p)?
            } else {
                get_board.call(board, &[])?.optional(c"tasks")?
            };
            let worktree = function(p, "", 1, 1, |_, a| a[0].optional(c"worktreePath"))?;
            call(values(or(jobs, obj(p)?)?)?, c"map", &[worktree])
        })?;
        let delete = p
            .get(c"env")?
            .get(c"MULTICC_WORKTREE_ORPHAN_DELETE")?
            .is_string("1")?;
        let input = fields(
            p,
            &[
                ("records", p.get(c"records")?),
                ("directories", p.get(c"directories")?),
                ("repoActor", p.get(c"repoActor")?),
                ("logger", p.get(c"logger")?),
                ("deleteOrphans", flag(p, delete)?),
                ("listTaskWorktreePaths", task_paths),
            ],
        )?;
        let api = p.get(c"getScannerApi")?.call_plain(&[])?;
        let scanner = call(api, c"createWorktreeOrphanScanner", &[input])?;
        p.get(c"setScanner")?.call_plain(&[scanner])?;
        call(scanner, c"start", &[])?;
        undef(p)
    })?
    .raw())
}

#[napi]
pub fn host_message_search_runtime(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(function(p, "messageSearchRuntime", 0, 0, |p, _| {
        p.get(c"create")?.call_plain(&[fields(
            p,
            &[
                ("dataDir", p.get(c"paths")?.get(c"root")?),
                ("logger", p.get(c"logger")?),
            ],
        )?])
    })?
    .raw())
}

#[napi]
pub fn host_router_active_turn(env: Env, sessions: Unknown<'_>) -> Result<sys::napi_value> {
    let sessions = L::new(&env, sessions);
    Ok(
        function(sessions, "activeTurnForSession", 1, 1, |sessions, a| {
            call(sessions, c"get", a)?.optional(c"_activeTurn")
        })?
        .raw(),
    )
}

#[napi]
pub fn host_heartbeat_warning(env: Env, logger: Unknown<'_>) -> Result<sys::napi_value> {
    let logger = L::new(&env, logger);
    Ok(function(logger, "logWarn", 2, 2, |logger, a| {
        let warn = logger.get(c"warn")?;
        let error = a[1];
        let message = if error.truthy()? && error.get(c"message")?.truthy()? {
            error.get(c"message")?
        } else {
            logger.global()?.get(c"String")?.call_plain(&[error])?
        };
        warn.call(logger, &[a[0], fields(logger, &[("error", message)])?])
    })?
    .raw())
}

#[napi]
pub fn host_report_provider_router(env: Env, ports: Unknown<'_>) -> Result<()> {
    let p = L::new(&env, ports);
    let runtime = p.get(c"runtime")?;
    let logger = p.get(c"logger")?;
    let info = logger.get(c"info")?;
    let detail = fields(
        p,
        &[
            ("mode", runtime.get(c"mode")?),
            ("portApiVersion", runtime.get(c"apiVersion")?),
            ("routerApiVersion", runtime.get(c"routerApiVersion")?),
            (
                "capabilities",
                or(runtime.get(c"routerCapabilities")?, obj(p)?)?,
            ),
        ],
    )?;
    info.call(logger, &[text(p, "provider_router_runtime")?, detail])?;
    Ok(())
}

#[napi]
pub fn host_directory_mutation_ports(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let list = function(p, "listByDir", 1, 1, |p, a| {
        call(p.get(c"records")?, c"listByDir", a)
    })?;
    let commit = function(p, "commitCrossFileWrite", 1, 1, |p, a| {
        call(p.get(c"owner")?, c"commitCrossFileWrite", a)
    })?;
    let save = function(p, "saveDirectories", 0, 0, |p, _| {
        let directory = p.get(c"getDirectoryModule")?.call_plain(&[])?;
        call(directory.get(c"repo")?, c"save", &[])?;
        undef(p)
    })?;
    Ok(fields(
        p,
        &[
            ("listByDir", list),
            ("commitCrossFileWrite", commit),
            ("saveDirectories", save),
        ],
    )?
    .raw())
}

#[napi]
pub fn host_user_input_resolved(env: Env, broadcast: Unknown<'_>) -> Result<sys::napi_value> {
    let broadcast = L::new(&env, broadcast);
    Ok(function(broadcast, "onResolved", 4, 4, |broadcast, a| {
        let event = fields(
            broadcast,
            &[
                ("type", text(broadcast, "user_input_resolved")?),
                ("requestId", a[1]),
                ("taskId", coalesce(a[2], null(broadcast)?)?),
            ],
        )?;
        event.spread_from(a[3])?;
        broadcast.call_plain(&[a[0], event])
    })?
    .raw())
}

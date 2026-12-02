//! Startup sequence for the compatibility host. Node supplies effects and live owners.
use crate::host_api::*;
use napi_derive::napi;
use std::ffi::CStr;

fn run<'a>(p: L<'a>, method: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    p.get(method)?.call_plain(args)
}

fn owner_call<'a>(p: L<'a>, owner: &CStr, method: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    call(p.get(owner)?, method, args)
}

fn warn<'a>(p: L<'a>, name: &str, error: L<'a>) -> Result<L<'a>> {
    owner_call(
        p,
        c"logger",
        c"warn",
        &[
            text(p, name)?,
            fields(p, &[("error", error.get(c"message")?)])?,
        ],
    )
}

#[napi]
pub fn host_workspace_startup_progress(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    if !p.get(c"enabled")?.is_string("1")? {
        return Ok(undef(p)?.raw());
    }
    Ok(function(
        p.get(c"console")?,
        "workspaceStartupProgress",
        1,
        1,
        |logger, a| {
            let json = call(logger.global()?.get(c"JSON")?, c"stringify", a)?;
            let message = call(
                text(logger, "[multicc-workspace-startup] ")?,
                c"concat",
                &[json],
            )?;
            call(logger, c"log", &[message])?;
            undef(logger)
        },
    )?
    .raw())
}

#[napi]
pub fn host_workspace_boot(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(methods(
        p,
        &[
            ("initWorktrees", 0, |p, _| {
                let options = spread(p.get(c"worktreeOptions")?)?;
                options.set(c"onProgress", p.get(c"progress")?)?;
                run(p, c"initializeSessionWorktrees", &[options])
            }),
            ("reconcileWorkspaces", 0, |p, _| {
                let hibernation = run(p, c"getHibernation", &[])?;
                call(hibernation, c"reconcileStartup", &[p.get(c"progress")?])
            }),
        ],
    )?
    .raw())
}

#[napi]
pub fn host_startup_repositories(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let migrate = then(undef(p)?, p, |p, _| {
        run(p, c"migrateProviderProtocols", &[])
    })?;
    let reconcile = then(migrate, p, |p, _| run(p, c"reconcileWorkspaces", &[]))?;
    let first_dir = then(reconcile, p, |p, _| run(p, c"ensureFirstDirectory", &[]))?;
    let worktrees = then(first_dir, p, |p, _| run(p, c"initWorktrees", &[]))?;
    let worktrees = recover(worktrees, p, |p, a| {
        owner_call(
            p,
            c"console",
            c"error",
            &[
                text(p, "[multicc] async repo startup failed:")?,
                a[0].get(c"message")?,
            ],
        )
    })?;
    let commander = then(worktrees, p, |p, _| run(p, c"migrateCommander", &[]))?;
    let commander = recover(commander, p, |p, a| run(p, c"commanderFailure", &[a[0]]))?;
    let tmux = then(commander, p, |p, _| run(p, c"recoverTmuxSessions", &[]))?;
    Ok(recover(tmux, p, |p, a| {
        owner_call(
            p,
            c"console",
            c"error",
            &[
                text(p, "[multicc] async tmux recovery failed:")?,
                a[0].get(c"message")?,
            ],
        )
    })?
    .raw())
}

#[napi]
pub fn host_register_shutdown_hooks(env: Env, ports: Unknown<'_>) -> Result<()> {
    let p = L::new(&env, ports);
    let hooks: [(&'static str, Action); 5] = [
        ("stopLedger", |p, _| {
            owner_call(p, c"turnLedger", c"stop", &[])
        }),
        ("closeWorkspace", |p, _| {
            async_result(p, || {
                then(owner_call(p, c"workspace", c"close", &[])?, p, |p, _| {
                    owner_call(p, c"taskShell", c"close", &[])?;
                    owner_call(p, c"admission", c"close", &[])?;
                    undef(p)
                })
            })
        }),
        ("closeCodex", |p, _| {
            let mount = p.get(c"codexProxyMounts")?.get(c"codex")?;
            let close = mount.optional(c"close")?;
            if close.nullish()? {
                undef(p)
            } else {
                close.call(mount, &[])
            }
        }),
        ("closeLimits", |p, _| {
            async_result(p, || {
                then(owner_call(p, c"limitCache", c"close", &[])?, p, |p, _| {
                    owner_call(p, c"quotaHistory", c"close", &[])?;
                    undef(p)
                })
            })
        }),
        ("closeUnattended", |p, _| {
            owner_call(p, c"unattended", c"shutdown", &[])
        }),
    ];
    for (name, hook) in hooks {
        owner_call(
            p,
            c"shutdownCoordinator",
            c"onClose",
            &[function(p, name, 0, 0, hook)?],
        )?;
    }
    Ok(())
}

fn pending_input<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let config = p.get(c"config")?;
    let next = call(p.get(c"keys")?, c"next", &[])?;
    if !next.get(c"done")?.truthy()? {
        return then(
            owner_call(
                config,
                c"userInput",
                c"pendingAsync",
                &[next.get(c"value")?],
            )?,
            p,
            pending_input,
        );
    }
    owner_call(config, c"admission", c"initialize", &[])?;
    then(
        owner_call(config, c"orchestration", c"start", &[])?,
        config,
        reconcile_unattended,
    )
}

fn reconcile_unattended<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let job = owner_call(p, c"unattended", c"reconcileStartup", &[])?;
    let job = recover(job, p, |p, a| {
        let error = a[0];
        let message = error.optional(c"message")?;
        let message = if message.truthy()? {
            message
        } else {
            string(fallback(error, V::from(""))?)?
        };
        owner_call(
            p,
            c"logger",
            c"warn",
            &[
                text(p, "unattended_startup_reconcile_failed")?,
                fields(p, &[("error", message)])?,
            ],
        )?;
        null(p)
    })?;
    then(job, p, |p, a| {
        let failed = a[0].optional(c"failedIds")?;
        let length = failed.optional(c"length")?;
        if length.truthy()? {
            owner_call(
                p,
                c"logger",
                c"warn",
                &[
                    text(p, "unattended_startup_reconcile_partial")?,
                    fields(p, &[("failed", length), ("sessionIds", failed)])?,
                ],
            )?;
        }
        let scheduler = p.get(c"orchestration")?.get(c"sessionScheduler")?;
        let keys = owner_call(p, c"records", c"keys", &[])?;
        let list = call(p.global()?.get(c"Array")?, c"from", &[keys])?;
        then(call(scheduler, c"queueSummaries", &[list])?, p, |p, a| {
            owner_call(p, c"workspace", c"hydrateQueueStatuses", &[a[0]])?;
            select_listener(p)
        })
    })
}

fn public_port(p: L<'_>) -> Result<L<'_>> {
    run(p, c"getPort", &[])
}

fn listen_error<'a>(p: L<'a>, error: L<'a>, server_error: bool) -> Result<L<'a>> {
    let detail = fields(
        p,
        &[
            ("host", p.get(c"bindHost")?),
            ("port", public_port(p)?),
            ("error", error.get(c"message")?),
        ],
    )?;
    if server_error {
        detail.set(c"code", error.get(c"code")?)?;
    }
    owner_call(p, c"logger", c"error", &[text(p, "listen_failed")?, detail])?;
    owner_call(p, c"process", c"exit", &[num(p, 1.)?])?;
    undef(p)
}

fn select_listener(p: L<'_>) -> Result<L<'_>> {
    let gateway = owner_call(
        p,
        c"gatewayChild",
        c"isGatewayChild",
        &[p.get(c"process")?.get(c"env")?],
    )?;
    let state = fields(p, &[("ports", p), ("gateway", gateway)])?;
    if gateway.truthy()? || !p.get(c"networkPolicy")?.get(c"development")?.truthy()? {
        return open_listener(state, &mut []);
    }
    state.set(c"requestedPort", public_port(p)?)?;
    let selected = async_result(state, || {
        run(p, c"selectListenPort", &[p.get(c"networkPolicy")?])
    })?;
    let selected = then(selected, state, |state, a| {
        let p = state.get(c"ports")?;
        run(p, c"setPort", &[a[0]])?;
        let previous = state.get(c"requestedPort")?;
        let selected = public_port(p)?;
        if !selected.equals(previous)? {
            owner_call(
                p,
                c"logger",
                c"warn",
                &[
                    text(p, "development_port_fallback")?,
                    fields(
                        p,
                        &[
                            ("requestedPort", previous),
                            ("selectedPort", selected),
                            ("host", p.get(c"bindHost")?),
                        ],
                    )?,
                ],
            )?;
        }
        undef(p)
    })?;
    let selected = recover(selected, state, |state, a| {
        listen_error(state.get(c"ports")?, a[0], false)
    })?;
    then(selected, state, open_listener)
}

fn open_listener<'a>(state: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let p = state.get(c"ports")?;
    let server = p.get(c"server")?;
    let on_listening = function(state, "onListening", 0, 0, |state, _| {
        run(
            state.get(c"ports")?,
            c"onListening",
            &[state.get(c"gateway")?],
        )
    })?;
    if state.get(c"gateway")?.truthy()? {
        let internal = owner_call(
            p,
            c"gatewayChild",
            c"internalPort",
            &[p.get(c"process")?.get(c"env")?],
        )?;
        owner_call(
            p,
            c"gatewayChild",
            c"listenBehindGateway",
            &[
                server,
                fields(
                    p,
                    &[
                        ("port", internal),
                        ("logger", p.get(c"logger")?),
                        ("onListening", on_listening),
                    ],
                )?,
            ],
        )?;
    } else {
        call(
            server,
            c"once",
            &[
                text(p, "error")?,
                function(p, "listenerError", 1, 1, |p, a| listen_error(p, a[0], true))?,
            ],
        )?;
        call(
            server,
            c"listen",
            &[public_port(p)?, p.get(c"bindHost")?, on_listening],
        )?;
    }
    undef(p)
}

#[napi]
pub fn host_start_service(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(async_result(p, || {
        let watcher = run(p, c"watchEffortCatalog", &[p.get(c"effortCatalogFile")?])?;
        then(watcher, p, |p, a| {
            owner_call(p, c"shutdownCoordinator", c"onClose", &[a[0]])?;
            then(owner_call(p, c"limitCache", c"ready", &[])?, p, |p, _| {
                then(p.get(c"startupRepoReady")?, p, |p, _| {
                    then(p.get(c"turnLedger")?.get(c"ready")?, p, |p, _| {
                        let keys = owner_call(p, c"records", c"keys", &[])?;
                        pending_input(fields(p, &[("config", p), ("keys", keys)])?, &mut [])
                    })
                })
            })
        })
    })?
    .raw())
}

fn tracked<'a>(p: L<'a>, timer: &CStr, handler: L<'a>, delay: L<'a>) -> Result<()> {
    let handle = run(p, timer, &[handler, delay])?;
    run(p, c"trackTimer", &[handle])?;
    Ok(())
}

fn logged_rejection<'a>(p: L<'a>, task: L<'a>, name: &'static str) -> Result<L<'a>> {
    call(
        task,
        c"catch",
        &[function(p, "warnOnFailure", 1, 1, move |p, a| {
            warn(p, name, a[0])
        })?],
    )
}

fn sweep<'a>(
    p: L<'a>,
    owner: &'static CStr,
    method: &'static CStr,
    error: &'static str,
) -> Result<L<'a>> {
    function(p, "runSweep", 0, 0, move |p, _| {
        logged_rejection(p, owner_call(p, owner, method, &[])?, error)
    })
}

fn report_listen(p: L<'_>) -> Result<()> {
    let port = public_port(p)?;
    let host = p.get(c"bindHost")?;
    let policy = p.get(c"networkPolicy")?;
    let fields = fields(
        p,
        &[
            ("host", host),
            ("port", port),
            ("remote", flag(p, policy.get(c"allowRemote")?.truthy()?)?),
            ("development", policy.get(c"development")?),
        ],
    )?;
    owner_call(
        p,
        c"logger",
        c"info",
        &[text(p, "server_listening")?, fields],
    )?;
    owner_call(p, c"lanDiscovery", c"reconcile", &[])?;
    let host = fold_string(host)?;
    let host = if host.contains(':') {
        format!("[{host}]")
    } else {
        host
    };
    let origin = format!("http://{host}:{}", fold_string(port)?);
    for notice in [
        format!("\n  MultiCC is running at {origin}\n"),
        format!("  Manage sessions at {origin}/manage\n"),
        "  Use Tailscale / ngrok for HTTPS access from external devices.\n".to_owned(),
    ] {
        owner_call(p, c"console", c"log", &[text(p, &notice)?])?;
    }
    Ok(())
}

fn start_listening_owners(p: L<'_>) -> Result<()> {
    run(p, c"seedTokenUsage", &[])?;
    let models = run(p, c"backfillReportedModels", &[])?;
    logged_rejection(p, models, "reported_model_backfill_failed")?;
    for owner in [c"skillSync", c"triggers", c"events", c"hibernation"] {
        owner_call(p, owner, c"start", &[])?;
    }
    let retention = sweep(
        p,
        c"taskBoard",
        c"sweepExpiredTasks",
        "task_history_retention_failed",
    )?;
    retention.call_plain(&[])?;
    tracked(
        p,
        c"setInterval",
        retention,
        num(p, 24. * 60. * 60. * 1000.)?,
    )?;
    run(p, c"startOrphanScanner", &[])?;
    if let Err(error) = owner_call(p, c"voiceHost", c"prepareBoot", &[]) {
        let error = match p.exception_value()? {
            Some(error) => error,
            None => error_value(p, &error.reason)?,
        };
        warn(p, "voice_boot_prepare_failed", error)?;
    }
    logged_rejection(
        p,
        owner_call(p, c"qwenAudio", c"reconcileAll", &[])?,
        "voice_reconcile_failed",
    )?;
    Ok(())
}

fn env_number<'a>(p: L<'a>, key: &CStr, default: L<'a>) -> Result<L<'a>> {
    let value = p.get(c"environment")?.get(key)?;
    let number = if value.truthy()? { value } else { default };
    call(p.global()?, c"Number", &[number])
}

fn start_monitors(p: L<'_>) -> Result<()> {
    let resident = run(p, c"createResidentPool", &[])?;
    tracked(
        p,
        c"setInterval",
        function(resident, "sweepResidentPool", 0, 0, |resident, _| {
            call(resident, c"sweep", &[])
        })?,
        call(resident, c"policy", &[])?.get(c"sweepMs")?,
    )?;
    let classify = function(p, "scanAndReclassify", 0, 0, |p, _| {
        run(p, c"scanAndReclassify", &[])
    })?;
    tracked(p, c"setTimeout", classify, num(p, 6000.)?)?;
    tracked(p, c"setInterval", classify, p.get(c"scanInterval")?)?;
    let processing = sweep(
        p,
        c"processingWatchdog",
        c"sweep",
        "processing_watchdog_sweep_failed",
    )?;
    tracked(p, c"setInterval", processing, p.get(c"processingInterval")?)?;
    let stalled = sweep(
        p,
        c"stalledTurnRecovery",
        c"sweep",
        "stalled_turn_recovery_sweep_failed",
    )?;
    let interval = env_number(
        p,
        c"MULTICC_STALLED_INTERVAL_MS",
        p.get(c"stalledInterval")?,
    )?;
    tracked(p, c"setInterval", stalled, interval)?;
    let logs = sweep(
        p,
        c"providerLogWatchdog",
        c"sweep",
        "provider_log_watchdog_sweep_failed",
    )?;
    tracked(
        p,
        c"setInterval",
        logs,
        p.get(c"providerLogWatchdog")?
            .get(c"PROVIDER_LOG_WATCHDOG_INTERVAL_MS")?,
    )
}

fn cleanup_artifacts<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let job = async_result(p, || {
        then(
            owner_call(p, c"docsRegistry", c"listPermanentArtifactIdsAsync", &[])?,
            p,
            |p, a| owner_call(p, c"artifacts", c"cleanupAsync", &[undef(p)?, a[0]]),
        )
    })?;
    recover(job, p, |p, _| {
        owner_call(
            p,
            c"logger",
            c"warn",
            &[text(p, "artifact_cleanup_pin_read_failed")?],
        )?;
        num(p, 0.)
    })
}

fn start_retention<'a>(p: L<'a>, gateway: L<'a>) -> Result<()> {
    let logs = sweep(p, c"logHousekeeping", c"runOnce", "log_housekeeping_failed")?;
    logs.call_plain(&[])?;
    tracked(p, c"setInterval", logs, p.get(c"logHousekeepingInterval")?)?;
    let artifacts = function(p, "cleanupArtifacts", 0, 0, cleanup_artifacts)?;
    artifacts.call_plain(&[])?;
    tracked(p, c"setInterval", artifacts, num(p, 6. * 3600. * 1000.)?)?;
    if !gateway.truthy()? {
        let retention = run(p, c"createAssistRetention", &[])?;
        let close = function(retention, "stopAssistRetention", 0, 0, |retention, _| {
            call(retention, c"stop", &[])
        })?;
        owner_call(p, c"shutdownCoordinator", c"onClose", &[close])?;
    }
    run(
        p,
        c"startRuntimeHomesJanitor",
        &[fields(
            p,
            &[
                (
                    "ttlDays",
                    env_number(
                        p,
                        c"MULTICC_RUNTIME_HOME_TTL_DAYS",
                        p.get(c"runtimeHomesDefaultTtl")?,
                    )?,
                ),
                ("trackTimer", p.get(c"trackTimer")?),
                (
                    "log",
                    function(p, "logRuntimeHomeCleanup", 1, 1, |p, a| {
                        owner_call(
                            p,
                            c"logger",
                            c"info",
                            &[
                                text(p, "runtime_home_cleanup")?,
                                fields(p, &[("message", a[0])])?,
                            ],
                        )
                    })?,
                ),
            ],
        )?],
    )?;
    Ok(())
}

fn start_refresh(p: L<'_>) -> Result<()> {
    let boot = text(p, "boot")?;
    let claude = owner_call(p, c"claudeRefresh", c"check", &[boot])?;
    then(claude, p, |p, _| {
        owner_call(p, c"claudeSurface", c"afterRefresh", &[text(p, "boot")?])
    })?;
    let periodic_claude = function(p, "refreshClaude", 0, 0, |p, _| {
        then(
            owner_call(p, c"claudeRefresh", c"check", &[])?,
            p,
            |p, _| {
                owner_call(
                    p,
                    c"claudeSurface",
                    c"afterRefresh",
                    &[text(p, "periodic")?],
                )
            },
        )
    })?;
    tracked(
        p,
        c"setInterval",
        periodic_claude,
        p.get(c"claudeRefreshInterval")?,
    )?;
    owner_call(p, c"codexRefresh", c"check", &[boot])?;
    logged_rejection(
        p,
        owner_call(p, c"codexAccounts", c"checkAll", &[boot])?,
        "codex_account_refresh_failed",
    )?;
    let codex = function(p, "refreshCodex", 0, 0, |p, _| {
        owner_call(p, c"codexRefresh", c"check", &[])
    })?;
    let codex_accounts = sweep(
        p,
        c"codexAccounts",
        c"checkAll",
        "codex_account_refresh_failed",
    )?;
    let interval = p.get(c"codexRefreshInterval")?;
    tracked(p, c"setInterval", codex, interval)?;
    tracked(p, c"setInterval", codex_accounts, interval)
}

#[napi]
pub fn host_server_listening(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(function(p, "onListening", 1, 1, |p, a| {
        report_listen(p)?;
        start_listening_owners(p)?;
        start_monitors(p)?;
        start_retention(p, a[0])?;
        start_refresh(p)?;
        run(p, c"setServiceReady", &[flag(p, true)?])?;
        undef(p)
    })?
    .raw())
}

//! The front door itself: bind the public port, spawn and supervise Node on a
//! loopback internal port, and serve each client connection over HTTP/1 with a
//! router whose fallback forwards to Node 1:1 with a PROXY v1 header in front.

use std::io;
use std::net::{TcpListener as StdListener, ToSocketAddrs};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use multicc_core::network_policy::{find_available_port, resolve_network_policy};
use serde_json::{Map, Value};
use tokio::net::{TcpListener, TcpSocket};

use crate::app::App;
use crate::args::ServeOptions;
use crate::backoff::RestartPolicy;
use crate::forward::{native_routes, serve_connection, UpstreamHandle};

const DEFAULT_UPSTREAM_WAIT_MS: u64 = 30_000;
/// §6: while Node is down, retry the upstream connection every 100ms.
const UPSTREAM_RETRY: Duration = Duration::from_millis(100);
/// How often the supervisor looks at the child.
const TICK: Duration = Duration::from_millis(50);

fn log(message: &str) {
    // eprintln! panics when stderr is gone (a closed pipe); a log line must
    // never take down the process that owns the public port.
    use std::io::Write;
    let _ = writeln!(io::stderr(), "[multicc-gateway] {message}");
}

/// `--version` of the front door, printed by `main.rs`.
pub async fn serve(mut options: ServeOptions) -> i32 {
    if let Err(error) = std::env::set_current_dir(&options.cwd) {
        log(&format!("cannot enter {}: {error}", options.cwd.display()));
        return 1;
    }
    options.cwd = match std::env::current_dir() {
        Ok(cwd) => cwd,
        Err(error) => {
            log(&format!(
                "cannot resolve gateway working directory: {error}"
            ));
            return 1;
        }
    };
    let env_file = if options.node_enabled() {
        options.cwd.join(".env")
    } else {
        multicc_core::dotenv::config_path(&options.cwd)
    };
    let dotenv_keys = load_dotenv(&env_file);
    prepare_windows_path();
    crate::egress_runtime::publish_host_runtime_manifest_default();
    let restart_exact_port = crate::init_restart_generation(&App::package_root(&options));
    let mut policy = match resolve_network_policy(&current_env()) {
        Ok(policy) => policy,
        Err(message) => {
            log(&message);
            return 1;
        }
    };
    let port = if options.ephemeral_loopback {
        policy.host = "127.0.0.1".to_string();
        0
    } else if policy.development
        && !restart_exact_port
        && std::env::var("MULTICC_RESTART_EXACT_PORT").ok().as_deref() != Some("1")
    {
        match find_available_port(i64::from(policy.port), &policy.host, 100) {
            Ok(port) => port,
            Err(message) => {
                log(&message);
                return 1;
            }
        }
    } else {
        policy.port
    };
    let listener = match bind_public(&policy.host, port) {
        Ok(listener) => listener,
        Err(error) => {
            // Node names this errno EADDRINUSE; the desktop supervisor and the
            // standalone launcher recognise a taken port by that word.
            let errno = if error.kind() == io::ErrorKind::AddrInUse {
                "EADDRINUSE: "
            } else {
                ""
            };
            log(&format!(
                "cannot bind {}:{port}: {errno}{error}",
                policy.host
            ));
            return 1;
        }
    };
    let bound = match listener.local_addr() {
        Ok(address) => address,
        Err(error) => {
            log(&format!("cannot read bound address: {error}"));
            return 1;
        }
    };
    let port = bound.port();
    policy.port = port;
    log(&format!(
        "listening on {}:{port}{}",
        policy.host,
        if policy.development {
            " (development port)"
        } else {
            ""
        }
    ));
    if !options.node_enabled() {
        // docs/gateway.md §8.1: the exact wording the no-node smoke test and
        // operators look for.
        log("node runtime disabled (--no-node): routes not owned by Rust answer 503 node_runtime_absent");
    }

    let upstream_wait = upstream_wait();
    // One router for every client connection; the per-connection upstream
    // handle is attached to each request by `serve_connection`.
    let app = Arc::new(App::from_env(&options, &policy));
    if !options.node_enabled() {
        let data_root = app.data_root.clone();
        let package_root = app.package_root.clone();
        let _ = tokio::task::spawn_blocking(move || {
            crate::app::runtime_security::secure_runtime_data(&data_root, &package_root);
        })
        .await;
    }
    // §8.1: `--no-node` has no child to own the access token, shutdown flag,
    // revision or WS-ticket table, so this process owns them itself. A missing
    // or unrepresentable token installs nothing: the auth-gated routes keep
    // their 503 `node_runtime_absent` answer instead of accepting a default
    // credential. `--node` never installs a local owner, so Node stays the one
    // owner.
    if options.node_enabled() {
        debug_assert!(
            !app.auth.has_local(),
            "a --node front door must not own a second auth runtime"
        );
    } else {
        app.host_lifecycle.remember_dotenv_keys(dotenv_keys.clone());
        match app.auth.initialize_native(&app.data_root, std::env::var("ACCESS_TOKEN").ok()) {
            Ok(true) => log("authentication runtime owned locally (--no-node)"),
            Ok(false) => log(
                "no ACCESS_TOKEN for the local authentication runtime: auth-gated routes answer 503 node_runtime_absent",
            ),
            Err(error) => log(&format!(
                "cannot install the local authentication runtime: {error}; auth-gated routes answer 503 node_runtime_absent"
            )),
        }
    }
    let root = app.data_root.clone();
    match tokio::task::spawn_blocking(move || crate::app::services::Runtime::load(&root)).await {
        Ok(Ok(runtime)) => {
            let _ = app.services.set(Arc::new(runtime));
        }
        _ => {
            log("cannot initialize service routes");
            return 1;
        }
    }
    if let Err(error) = crate::app::external_workspaces::initialize(&app).await {
        log(&format!(
            "cannot initialize external workspaces: {}",
            error.code
        ));
        return 1;
    }
    let orchestration_worker = if !options.node_enabled() {
        let root = app.data_root.clone();
        if let Err(error) = crate::router_tools::install(&app, bound) {
            log(&format!("cannot install native Router tools: {error}"));
            return 1;
        }
        let (package, home) = (app.package_root.clone(), app.home_dir.clone());
        match tokio::task::spawn_blocking(move || {
            multicc_core::skills::install_bundled(&package, &home)
        })
        .await
        {
            Ok(Ok(report)) => {
                for (name, result) in report {
                    match result {
                        Ok(true) => log(&format!("installed bundled skill {name}")),
                        Err(error) => log(&format!("cannot install bundled skill {name}: {error}")),
                        Ok(false) => (),
                    }
                }
            }
            Ok(Err(error)) => log(&format!("cannot install bundled skills: {error}")),
            Err(error) => log(&format!("bundled skill installer stopped: {error}")),
        }
        let records_root = root.clone();
        let records = tokio::task::spawn_blocking(move || {
            multicc_core::session_records::SessionRecords::open(&records_root)
        })
        .await
        .unwrap_or_else(|error| Err(error.to_string()));
        let records = match records {
            Ok(records) => Arc::new(records),
            Err(error) => {
                log(&format!("cannot initialize session records: {error}"));
                return 1;
            }
        };
        if app.session_records.set(records).is_err() {
            log("session records are already initialized");
            return 1;
        }
        if let Err(error) = crate::app::directory_list::initialize_directories(&app).await {
            log(&format!("cannot initialize default directory: {error}"));
        }
        if let Err(error) = crate::app::source_workspaces::initialize(&app).await {
            log(&format!(
                "cannot initialize source workspaces: {}",
                error.code
            ));
            return 1;
        }
        let jobs_root = root.clone();
        match tokio::task::spawn_blocking(move || {
            crate::app::aux_runtime::Runtime::open(&jobs_root)
        })
        .await
        {
            Ok(Ok(runtime)) => {
                let _ = app.aux_jobs.set(Arc::new(runtime));
            }
            _ => {
                log("cannot acquire background job store; check data directory ownership and active gateways");
                return 1;
            }
        }
        if let Err(error) = crate::ws_chat_native::session_list::ensure_aux(&app).await {
            log(&format!("cannot initialize Aux session: {error}"));
        }
        if let Err(error) = crate::ws_chat_native::adopt_first_tasks(&app).await {
            log(&format!("cannot complete task-first adoption: {error}"));
        }
        let recovered_turns = match crate::app::orchestration_routes::initialize(&app).await {
            Ok(recovered) => recovered,
            Err(error) => {
                log(&format!("cannot initialize native orchestration: {error}"));
                return 1;
            }
        };
        match crate::app::air_routes::native::recover_pending_operations(&app).await {
            Ok(recovered) => {
                let deferred = ["workspaceMaintenance", "employeeAssignments", "relocations"]
                    .iter()
                    .flat_map(|key| recovered[*key].as_array().into_iter().flatten())
                    .filter(|operation| operation["ok"] == false)
                    .count();
                if deferred > 0 {
                    log(&format!("Air recovery left {deferred} operations pending"));
                }
            }
            Err(error) => {
                log(&format!("cannot recover native Air operations: {error}"));
                return 1;
            }
        }
        match crate::app::orchestration_routes::start(&app, recovered_turns).await {
            Ok(worker) => Some(worker),
            Err(error) => {
                log(&format!("cannot start native orchestration: {error}"));
                return 1;
            }
        }
    } else {
        None
    };
    let remote_dispatch_worker = orchestration_worker.is_some().then(|| {
        tokio::spawn(crate::app::cross_machine_dispatch::recover_remote(
            Arc::downgrade(&app),
        ))
    });
    let background_worker = if orchestration_worker.is_some() {
        match crate::app::orchestration_routes::background_delivery::start(&app).await {
            Ok(worker) => Some(worker),
            Err(error) => {
                log(&format!("cannot start native background delivery: {error}"));
                return 1;
            }
        }
    } else {
        None
    };
    let aux_worker = app
        .aux_jobs
        .get()
        .map(|rt| tokio::spawn(rt.clone().run(app.clone())));
    let classify_scan_worker = (!options.node_enabled())
        .then(|| crate::app::turn_classify::start_periodic_scan(app.clone()));
    let message_search_worker =
        (!options.node_enabled()).then(|| crate::app::message_search_worker::start(app.clone()));
    let cron_worker = if options.node_enabled() {
        None
    } else {
        let records = match app.session_records() {
            Ok(records) => records,
            Err(error) => {
                log(&format!(
                    "cannot access session records for scheduled work: {error}"
                ));
                return 1;
            }
        };
        if let Err(error) = crate::app::unattended_runtime::recover(&app, &records).await {
            log(&format!("cannot recover unattended work: {error}"));
            return 1;
        }
        Some(tokio::spawn(crate::app::cron_runtime::run(
            app.clone(),
            records,
        )))
    };
    let trigger_worker = (!options.node_enabled()).then(|| {
        tokio::spawn(crate::app::trigger_scheduler::run_trigger_loop(Arc::clone(
            &app,
        )))
    });
    let account_worker =
        (!options.node_enabled()).then(|| crate::app::account_routes::start_refresh(&app));
    let orphan_worker = (!options.node_enabled()).then(|| {
        Arc::new(crate::app::directory_list::OrphanScanner::default())
            .start(app.clone(), crate::app::task_routes::task_worktree_paths)
    });
    let docs_probe_worker = (!app.node_enabled).then(|| {
        tokio::spawn(crate::app::docs_memory_routes::run_service_probes(
            app.clone(),
        ))
    });
    let channel_worker = if options.node_enabled() {
        None
    } else {
        Some(crate::app::resident_channels::start(&app, port).await)
    };
    let plugin_catalog_worker = (!options.node_enabled())
        .then(|| tokio::spawn(crate::app::plugins::catalog::run(app.clone())));
    let archive_worker = (!options.node_enabled() && !options.ephemeral_loopback).then(|| {
        tokio::spawn(crate::app::air_routes::native::run_archive_inactive_loop(
            app.clone(),
        ))
    });
    let maintenance_workers =
        (!options.node_enabled()).then(|| crate::app::maintenance::start(Arc::clone(&app)));
    let extra_maintenance_workers = (!options.node_enabled() && !options.ephemeral_loopback)
        .then(|| crate::app::maintenance_extra::start_extra_workers(Arc::clone(&app)));
    let tunnel_monitor_worker =
        (!options.node_enabled() && !options.ephemeral_loopback).then(|| {
            tokio::spawn(crate::app::tunnel_settings::run_monitor_loop(Arc::clone(
                &app,
            )))
        });
    let skill_sync_worker = (!options.node_enabled() && !options.ephemeral_loopback).then(|| {
        tokio::spawn(crate::app::skill_sync_native::run_periodic_loop(
            Arc::clone(&app),
        ))
    });
    let pricing_worker = (!options.node_enabled() && !options.ephemeral_loopback)
        .then(|| crate::app::quota_routes::start_pricing(&app));
    let lan_discovery_handle = if !options.node_enabled() && !options.ephemeral_loopback {
        crate::lan_discovery::start_with_host(Arc::clone(&app), &policy.host, port).await
    } else {
        None
    };
    if !options.node_enabled() && !options.ephemeral_loopback {
        crate::app::cli_tools_native::start_update_watch(Arc::clone(&app), app.cli_tools.clone());
        let app_agent = Arc::clone(&app);
        tokio::spawn(async move {
            let _ = crate::app::host_ops_routes::ensure_agent_on_start(&app_agent).await;
        });
        tokio::spawn(crate::app::cdpd_provisioner::ensure_on_start(
            app.package_root.clone(),
            app.home_dir.clone(),
        ));
        if let Ok(records) = app.session_records() {
            let voice_native = Arc::clone(&app.voice_native);
            tokio::spawn(async move {
                voice_native.reconcile_on_boot(&records).await;
            });
        }
    }
    // One supervisor for the front door's own `multicc-remote` child. The HTTP
    // forwarder, the WS bridge and the annotation relay all share this `Arc`:
    // the process contract has exactly one owner of the child's stdin lifeline,
    // so a per-surface supervisor would spawn a second child and split the
    // loopback port/secret. `RemoteChild::new` does not spawn — the child starts
    // on the first `ensure()` — so constructing it here costs nothing until a
    // remote-screen request arrives, and `--no-node` gets it too because the
    // child belongs to the front door, not to Node.
    let remote_dir =
        crate::remote_child::remote_screen_dir(&app.data_root, &app.package_root, &app.home_dir);
    let remote_child = Arc::new(crate::remote_child::RemoteChild::new(
        crate::remote_child::Config::new(remote_dir.clone()),
    ));
    let _ = app.remote_child.set(Arc::clone(&remote_child));
    let _ = app
        .remote_screen
        .set(Arc::new(crate::app::remote_screen::RemoteScreen::new(
            Arc::clone(&remote_child),
        )));
    let _ = app
        .remote_ws
        .set(Arc::new(crate::ws_remote_screen::RemoteScreenWs::new(
            Arc::clone(&remote_child),
        )));
    let _ = app.remote_annotation.set(Arc::new(
        crate::app::remote_annotation::RemoteAnnotation::new(remote_child, remote_dir),
    ));
    let router = native_routes(Arc::clone(&app));
    // `--no-node`: no child is ever constructed, polled or restarted. The
    // supervisor is `None` and each connection gets a fail-closed upstream.
    let mut supervisor = options.node_enabled().then(|| {
        Supervisor::new(
            &options,
            port,
            RestartPolicy::new(backoff_scale()),
            dotenv_keys,
            Arc::clone(&app.auth),
        )
    });
    if let Some(supervisor) = supervisor.as_mut() {
        supervisor.start();
    }
    let mut signals = match Signals::new() {
        Ok(signals) => signals,
        Err(error) => {
            log(&format!("cannot install signal handlers: {error}"));
            return 1;
        }
    };
    let mut parent_lifeline = options.stdin_lifeline.then(watch_stdin);
    let power_worker = if options.node_enabled() {
        None
    } else {
        app.power.start().await
    };
    let assist_dir =
        crate::remote_child::assist_dir(&app.data_root, &app.package_root, &app.home_dir);
    let (stop_assist, stopped) = tokio::sync::oneshot::channel();
    let assist_worker = tokio::spawn(multicc_core::assist_snapshots::run(assist_dir, stopped));
    let effort_worker = crate::effort_catalog_update::start(Arc::clone(&app)).await;
    let intelligence_worker = crate::intelligence_catalog_update::start(Arc::clone(&app)).await;
    let eval_rules_worker = crate::task_eval_rules_update::start(Arc::clone(&app)).await;
    let mut shutting_down = false;
    let mut exit_code: Option<i32> = None;

    loop {
        tokio::select! {
            accepted = listener.accept(), if !shutting_down => {
                match accepted {
                    Ok((stream, peer)) => {
                        let local = stream.local_addr().unwrap_or(peer);
                        let upstream = match supervisor.as_mut() {
                            Some(supervisor) => UpstreamHandle::new(
                                supervisor.upstream_port(),
                                upstream_wait,
                                peer,
                                local,
                            ),
                            // No child exists at all: the fallback answers 503
                            // `node_runtime_absent` without waiting.
                            None => UpstreamHandle::absent(peer, local),
                        };
                        let router = router.clone();
                        tokio::spawn(async move {
                            let _ = stream.set_nodelay(true);
                            serve_connection(stream, router, upstream).await;
                        });
                    }
                    Err(error) => {
                        log(&format!("accept failed: {error}"));
                        tokio::time::sleep(UPSTREAM_RETRY).await;
                    }
                }
            }
            _ = app.host_lifecycle.wait(), if !shutting_down && !options.node_enabled() => {
                shutting_down = true;
                app.host_lifecycle.begin_shutdown();
                app.auth.begin_shutdown();
                log("host lifecycle requested shutdown; no longer accepting connections");
                exit_code = Some(0);
            }
            signal = signals.next() => {
                match signal {
                    GatewaySignal::Hangup => log("SIGHUP ignored"),
                    GatewaySignal::Interrupt | GatewaySignal::Terminate => {
                        if !shutting_down {
                            shutting_down = true;
                            app.host_lifecycle.begin_shutdown();
                            // `--no-node`: publish the stop in the local
                            // snapshot before we exit, so in-flight requests
                            // still inside the router see SERVER_SHUTTING_DOWN.
                            app.auth.begin_shutdown();
                            if supervisor.is_some() {
                                log("stop signal received; forwarding it to node and no longer accepting");
                            } else {
                                log("stop signal received; no node to stop, no longer accepting");
                            }
                        }
                        // `request_stop` is false when there is no Node to
                        // wait for: with `--no-node` we are done immediately.
                        if !supervisor
                            .as_mut()
                            .is_some_and(|supervisor| supervisor.request_stop(signal))
                        {
                            exit_code = Some(0);
                        }
                    }
                }
            }
            _ = parent_gone(&mut parent_lifeline) => {
                parent_lifeline = None;
                if !shutting_down {
                    shutting_down = true;
                    app.host_lifecycle.begin_shutdown();
                    if !options.node_enabled() {
                        app.host_lifecycle.response_grace().await;
                    }
                    // Same as a stop signal: the local snapshot learns first.
                    app.auth.begin_shutdown();
                    if supervisor.is_some() {
                        log("stdin closed by our parent; stopping node and no longer accepting");
                    } else {
                        log("stdin closed by our parent; no node to stop, no longer accepting");
                    }
                }
                if !supervisor
                    .as_mut()
                    .is_some_and(|supervisor| supervisor.request_stop(GatewaySignal::Interrupt))
                {
                    exit_code = Some(0);
                }
            }
            _ = tokio::time::sleep(TICK) => {}
        }

        if let Some(supervisor) = supervisor.as_mut() {
            if let Some((code, ran_for)) = supervisor.poll() {
                if shutting_down {
                    log(&format!("node exited with {code}"));
                    exit_code = Some(code);
                } else if code == 0 {
                    // §7: Node only exits 0 on its own when it was asked to stop
                    // for good (/api/desktop-shutdown) or to be restarted by
                    // whoever started us (/api/restart in desktop mode). Either
                    // way the decision is our parent's, exactly as it was before a
                    // front door stood in between.
                    log("node exited with 0 on its own; stopping");
                    exit_code = Some(0);
                } else {
                    log(&format!("node exited with {code}; scheduling a restart"));
                    supervisor.schedule_restart(code, ran_for);
                }
            }
            // A restart that falls due in the same tick as a stop signal must not
            // spawn a Node we are about to abandon.
            if !shutting_down {
                supervisor.start_if_due();
            }
        }
        if exit_code.is_some() {
            break;
        }
    }
    // Drain the front door's own remote child after Node has already been asked
    // to stop and reaped, so the two children's stop order is unchanged: closing
    // its stdin is the lifeline the process contract watches
    // (docs/remote-screen-process.md §1), so it exits with the front door
    // instead of lingering as an orphan. `--no-node` reaches here too, having no
    // Node to wait for.
    if let Some((stop, worker)) = power_worker {
        let _ = stop.send(());
        let _ = worker.await;
    }
    app.host_doctors.shutdown().await;
    app.voice_native.shutdown().await;
    if let Some(worker) = classify_scan_worker {
        worker.abort();
        let _ = worker.await;
    }
    if let Some(worker) = message_search_worker {
        worker.abort();
        let _ = worker.await;
    }
    if let Some(worker) = aux_worker {
        worker.abort();
        let _ = worker.await;
    }
    if let Some(worker) = background_worker {
        worker.abort();
        let _ = worker.await;
    }
    if let Some(worker) = remote_dispatch_worker {
        worker.abort();
        let _ = worker.await;
    }
    if let Some(worker) = cron_worker {
        worker.abort();
        let _ = worker.await;
    }
    if let Some(worker) = trigger_worker {
        worker.abort();
        let _ = worker.await;
    }
    if !options.node_enabled() && !app.native_chat.drain(&app).await {
        log("native chat writers still require exit verification");
    }
    if let Some(worker) = orchestration_worker {
        worker.abort();
        let _ = worker.await;
    }
    if let Some(worker) = account_worker {
        worker.abort();
        let _ = worker.await;
    }
    if let Some(worker) = orphan_worker {
        worker.abort();
        let _ = worker.await;
    }
    if let Some(worker) = docs_probe_worker {
        worker.abort();
        let _ = worker.await;
    }
    if let Some(worker) = plugin_catalog_worker {
        worker.abort();
        let _ = worker.await;
    }
    if let Some(worker) = archive_worker {
        worker.abort();
        let _ = worker.await;
    }
    if let Some(workers) = maintenance_workers {
        workers.stop().await;
    }
    if let Some(workers) = extra_maintenance_workers {
        for worker in workers {
            worker.abort();
            let _ = worker.await;
        }
    }
    if let Some(worker) = tunnel_monitor_worker {
        worker.abort();
        let _ = worker.await;
    }
    if let Some(worker) = skill_sync_worker {
        worker.abort();
        let _ = worker.await;
    }
    if let Some(worker) = pricing_worker {
        worker.abort();
        let _ = worker.await;
    }
    if let Some(handle) = lan_discovery_handle {
        handle.stop().await;
    }
    if let Some(worker) = channel_worker {
        worker.stop().await;
    }
    app.ops_terminal.shutdown().await;
    if let Err(error) = app.terminals.shutdown().await {
        log(&format!("terminal shutdown failed: {error}"));
        exit_code = Some(1);
    }
    let _ = stop_assist.send(());
    effort_worker.abort();
    let _ = effort_worker.await;
    intelligence_worker.abort();
    let _ = intelligence_worker.await;
    eval_rules_worker.abort();
    let _ = eval_rules_worker.await;
    let _ = assist_worker.await;
    if let Some(remote) = app.remote_child.get() {
        remote.shutdown().await;
    }
    exit_code.unwrap_or(0)
}

/// §2: returns the keys this front door took from `.env`, so the child does
/// not inherit them: Node reads `.env` itself, and a value the UI rewrote
/// there (ACCESS_TOKEN) must win when Node is relaunched.
fn load_dotenv(path: &Path) -> Vec<String> {
    // §2: a missing .env is not an error.
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    // Node's readFileSync(path, 'utf8') replaces invalid sequences.
    let text = String::from_utf8_lossy(&bytes);
    multicc_core::dotenv::apply_to_process_env(&text)
        .into_iter()
        .map(|(key, _)| key)
        .collect()
}

#[cfg(windows)]
fn prepare_windows_path() {
    let local_app_data = std::env::var("LOCALAPPDATA").ok().filter(|v| !v.is_empty());
    let mut git_install_paths = Vec::new();
    for var in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Ok(root) = std::env::var(var) {
            if !root.is_empty() {
                git_install_paths.push(format!("{root}\\Git"));
            }
        }
    }
    if let Some(local) = local_app_data.as_deref() {
        git_install_paths.push(format!("{local}\\Programs\\Git"));
    }
    let input = serde_json::json!({
        "localAppData": local_app_data,
        "gitInstallPaths": git_install_paths,
    })
    .to_string();
    let Ok(raw) = multicc_core::windows_tools::scan(&input) else {
        return;
    };
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return;
    };
    let Some(dirs) = parsed.get("pathDirs").and_then(serde_json::Value::as_array) else {
        return;
    };
    let current_path = std::env::var_os("PATH").unwrap_or_default();
    let mut entries: Vec<std::path::PathBuf> = std::env::split_paths(&current_path).collect();
    let mut changed = false;
    for dir in dirs.iter().filter_map(serde_json::Value::as_str) {
        let candidate = std::path::PathBuf::from(dir);
        if !entries
            .iter()
            .any(|existing| existing.to_string_lossy().eq_ignore_ascii_case(dir))
        {
            entries.push(candidate);
            changed = true;
        }
    }
    if changed {
        if let Ok(joined) = std::env::join_paths(entries) {
            std::env::set_var("PATH", joined);
        }
    }
}

#[cfg(not(windows))]
fn prepare_windows_path() {}

fn current_env() -> Map<String, Value> {
    std::env::vars()
        .map(|(key, value)| (key, Value::String(value)))
        .collect()
}

fn upstream_wait() -> Duration {
    let milliseconds = std::env::var("MULTICC_GATEWAY_UPSTREAM_WAIT_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(DEFAULT_UPSTREAM_WAIT_MS);
    Duration::from_millis(milliseconds)
}

fn backoff_scale() -> f64 {
    std::env::var("MULTICC_GATEWAY_BACKOFF_SCALE")
        .ok()
        .and_then(|value| value.parse::<f64>().ok())
        .unwrap_or(1.0)
}

/// Node's `server.listen` uses a backlog of 511; std's default is 128.
const NODE_BACKLOG: u32 = 511;

fn bind_public(host: &str, port: u16) -> io::Result<TcpListener> {
    let mut last_error = None;
    for address in (host, port).to_socket_addrs()? {
        let attempt = || -> io::Result<TcpListener> {
            let socket = if address.is_ipv4() {
                TcpSocket::new_v4()?
            } else {
                TcpSocket::new_v6()?
            };
            // libuv sets SO_REUSEADDR on every Unix listener.
            #[cfg(unix)]
            socket.set_reuseaddr(true)?;
            socket.bind(address)?;
            socket.listen(NODE_BACKLOG)
        };
        match attempt() {
            Ok(listener) => return Ok(listener),
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error
        .unwrap_or_else(|| io::Error::new(io::ErrorKind::AddrNotAvailable, "no address to bind")))
}

/// §3: bind `127.0.0.1:0`, keep the number, release the probe socket.
fn reserve_internal_port() -> io::Result<u16> {
    let listener = StdListener::bind(("127.0.0.1", 0))?;
    let port = listener.local_addr()?.port();
    drop(listener);
    Ok(port)
}

/// Exit 75 means "this internal port is taken", so the replacement must not be
/// the same number. The probe for the old port was released before Node even
/// started, so a fresh `:0` bind can hand it back; retry a few times.
fn reserve_other_internal_port(previous: u16) -> io::Result<u16> {
    for _ in 0..64 {
        let port = reserve_internal_port()?;
        if port != previous {
            return Ok(port);
        }
    }
    reserve_internal_port()
}

// ── supervision ─────────────────────────────────────────────────────────────

struct Node {
    _auth: crate::auth_control::Registration,
    child: Child,
    started: Instant,
    /// Node's stdin. Never written: it only has to stay open. Whenever this
    /// process goes away (clean exit, panic, SIGKILL) the kernel closes it and
    /// Node reads EOF and shuts itself down, so it can never outlive us as an
    /// orphan still running every timer and CLI turn (docs/gateway.md §3).
    /// Windows has no signals: closing it on purpose is how a stop reaches Node.
    #[cfg_attr(unix, allow(dead_code))]
    lifeline: Option<ChildStdin>,
}

struct Supervisor<'a> {
    options: &'a ServeOptions,
    public_port: u16,
    internal_port: u16,
    upstream_port: Arc<AtomicU16>,
    node: Option<Node>,
    restart_at: Option<Instant>,
    policy: RestartPolicy,
    dotenv_keys: Vec<String>,
    auth: Arc<crate::auth_control::Bridge>,
}

impl<'a> Supervisor<'a> {
    fn new(
        options: &'a ServeOptions,
        public_port: u16,
        policy: RestartPolicy,
        dotenv_keys: Vec<String>,
        auth: Arc<crate::auth_control::Bridge>,
    ) -> Self {
        // No child exists yet: any value will do until `start` reserves one.
        Self {
            options,
            public_port,
            internal_port: 0,
            upstream_port: Arc::new(AtomicU16::new(0)),
            node: None,
            restart_at: None,
            policy,
            dotenv_keys,
            auth,
        }
    }

    fn upstream_port(&self) -> Arc<AtomicU16> {
        Arc::clone(&self.upstream_port)
    }

    /// Passes a stop on to Node: the same signal on Unix, EOF on its lifeline
    /// on Windows (both end in Node's graceful shutdown). False when there is
    /// no Node to wait for.
    fn request_stop(&mut self, signal: GatewaySignal) -> bool {
        let Some(node) = self.node.as_mut() else {
            return false;
        };
        #[cfg(unix)]
        forward_signal(node.child.id(), signal);
        #[cfg(not(unix))]
        {
            let _ = signal;
            node.lifeline = None;
        }
        true
    }

    fn start(&mut self) {
        if self.internal_port == 0 {
            match reserve_internal_port() {
                Ok(port) => self.internal_port = port,
                Err(error) => {
                    log(&format!("cannot reserve an internal port: {error}"));
                    self.restart_at = Some(Instant::now() + Duration::from_millis(500));
                    return;
                }
            }
        }
        self.upstream_port
            .store(self.internal_port, Ordering::SeqCst);
        let auth = match self.auth.open() {
            Ok(auth) => auth,
            Err(_) => {
                log("cannot bind authentication control channel");
                self.restart_at = Some(Instant::now() + Duration::from_millis(500));
                return;
            }
        };
        match spawn_node(
            self.options,
            self.public_port,
            self.internal_port,
            &self.dotenv_keys,
            &auth,
        ) {
            Ok(mut child) => {
                log(&format!(
                    "node started (pid {}), internal port {}",
                    child.id(),
                    self.internal_port
                ));
                let lifeline = child.stdin.take();
                self.node = Some(Node {
                    _auth: auth,
                    child,
                    started: Instant::now(),
                    lifeline,
                });
                self.restart_at = None;
            }
            Err(error) => {
                log(&format!(
                    "cannot start {}: {error}",
                    self.options.node.as_deref().unwrap_or("node")
                ));
                self.restart_at =
                    Some(Instant::now() + self.policy.next_delay(Some(1), Duration::ZERO));
            }
        }
    }

    fn start_if_due(&mut self) {
        if self.node.is_some() {
            return;
        }
        if let Some(at) = self.restart_at {
            if Instant::now() >= at {
                self.restart_at = None;
                self.start();
            }
        }
    }

    /// Returns the child's exit code and how long it ran, and clears it.
    fn poll(&mut self) -> Option<(i32, Duration)> {
        let node = self.node.as_mut()?;
        match node.child.try_wait() {
            Ok(Some(status)) => {
                let code = exit_status_code(status);
                let ran_for = node.started.elapsed();
                self.node = None;
                // Until the replacement starts, the old internal port belongs
                // to nobody; another process could take it and receive client
                // bytes. Clients wait on 0 instead.
                self.upstream_port.store(0, Ordering::SeqCst);
                Some((code, ran_for))
            }
            Ok(None) => None,
            Err(error) => {
                log(&format!("cannot poll node: {error}"));
                None
            }
        }
    }

    fn schedule_restart(&mut self, code: i32, ran_for: Duration) {
        // §4/§7: exit 75 means the internal port was taken; pick a new one.
        if code == 75 {
            match reserve_other_internal_port(self.internal_port) {
                Ok(port) => {
                    self.internal_port = port;
                    log(&format!("internal port collision; trying {port} next"));
                }
                Err(error) => log(&format!("cannot reserve a new internal port: {error}")),
            }
        }
        self.restart_at = Some(Instant::now() + self.policy.next_delay(Some(code), ran_for));
    }
}

fn spawn_node(
    options: &ServeOptions,
    public_port: u16,
    internal_port: u16,
    dotenv_keys: &[String],
    auth: &crate::auth_control::Registration,
) -> io::Result<Child> {
    let Some(node) = options.node.as_deref() else {
        return Err(io::Error::other("node runtime disabled (--no-node)"));
    };
    let mut command = Command::new(node);
    for key in dotenv_keys {
        command.env_remove(key);
    }
    command
        .current_dir(&options.cwd)
        .arg(&options.script)
        .args(&options.script_args)
        .env("MULTICC_GATEWAY_CHILD", "1")
        .env("MULTICC_GATEWAY_AUTH_PORT", auth.port.to_string())
        .env("MULTICC_GATEWAY_AUTH_CAPABILITY", &auth.capability)
        .env_remove("MULTICC_GATEWAY_SOURCE_PORT")
        .env_remove("MULTICC_GATEWAY_SOURCE_CAPABILITY")
        .env_remove("MULTICC_GATEWAY_CHAT_PORT")
        .env_remove("MULTICC_GATEWAY_CHAT_CAPABILITY")
        .env("MULTICC_GATEWAY_INTERNAL_PORT", internal_port.to_string())
        .env("MULTICC_GATEWAY_PID", std::process::id().to_string())
        .env("PORT", public_port.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    // A desktop launcher starts us without a console. Without this flag
    // Windows would give the Node console program a new, visible one.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command.spawn()
}

/// §7 `--stdin-lifeline`: a blocking reader thread that reports EOF (or a read
/// error) once. The bytes themselves mean nothing.
fn watch_stdin() -> tokio::sync::oneshot::Receiver<()> {
    let (gone, receiver) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        use std::io::Read;
        let mut stdin = io::stdin();
        let mut buffer = [0u8; 256];
        while let Ok(read) = stdin.read(&mut buffer) {
            if read == 0 {
                break;
            }
        }
        let _ = gone.send(());
    });
    receiver
}

async fn parent_gone(lifeline: &mut Option<tokio::sync::oneshot::Receiver<()>>) {
    match lifeline {
        Some(receiver) => {
            let _ = receiver.await;
        }
        None => std::future::pending().await,
    }
}

fn exit_status_code(status: ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return 128 + signal;
        }
    }
    1
}

// ── signals ─────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GatewaySignal {
    Interrupt,
    Terminate,
    Hangup,
}

#[cfg(unix)]
pub struct Signals {
    interrupt: tokio::signal::unix::Signal,
    terminate: tokio::signal::unix::Signal,
    hangup: tokio::signal::unix::Signal,
}

#[cfg(unix)]
impl Signals {
    pub fn new() -> io::Result<Self> {
        use tokio::signal::unix::{signal, SignalKind};
        Ok(Self {
            interrupt: signal(SignalKind::interrupt())?,
            terminate: signal(SignalKind::terminate())?,
            hangup: signal(SignalKind::hangup())?,
        })
    }

    pub async fn next(&mut self) -> GatewaySignal {
        tokio::select! {
            _ = self.interrupt.recv() => GatewaySignal::Interrupt,
            _ = self.terminate.recv() => GatewaySignal::Terminate,
            _ = self.hangup.recv() => GatewaySignal::Hangup,
        }
    }
}

#[cfg(not(unix))]
pub struct Signals;

#[cfg(not(unix))]
impl Signals {
    pub fn new() -> io::Result<Self> {
        Ok(Self)
    }

    pub async fn next(&mut self) -> GatewaySignal {
        let _ = tokio::signal::ctrl_c().await;
        GatewaySignal::Interrupt
    }
}

#[cfg(unix)]
fn forward_signal(pid: u32, signal: GatewaySignal) {
    let number = match signal {
        GatewaySignal::Interrupt => libc::SIGINT,
        GatewaySignal::Terminate => libc::SIGTERM,
        GatewaySignal::Hangup => libc::SIGHUP,
    };
    // SAFETY: kill(2) with a pid we spawned and a signal number from libc.
    unsafe {
        libc::kill(pid as libc::pid_t, number);
    }
}

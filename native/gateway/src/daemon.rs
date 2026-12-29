//! The pure-Rust gateway daemon: binds the public port, initializes all native
//! subsystems and background workers, and serves each accepted client
//! connection over HTTP/1 + WebSocket.

use std::io;
use std::net::ToSocketAddrs;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use multicc_core::network_policy::{find_available_port, resolve_network_policy};
use serde_json::{Map, Value};
use tokio::net::{TcpListener, TcpSocket};

use crate::app::App;
use crate::args::ServeOptions;
use crate::forward::{native_routes, serve_connection, UpstreamHandle};

/// Backoff after a transient `accept()` error.
const ACCEPT_RETRY: Duration = Duration::from_millis(100);

fn log(message: &str) {
    // eprintln! panics when stderr is gone (a closed pipe); a log line must
    // never take down the process that owns the public port.
    use std::io::Write;
    let _ = writeln!(io::stderr(), "[multicc-gateway] {message}");
}

/// Pure-Rust `multicc-gateway serve` entry point.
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
    let env_file = multicc_core::dotenv::config_path(&options.cwd);
    // Start and isolate the stdin lifeline before spawning any background
    // workers or child processes so no child can inherit or mutate fd 0.
    let mut parent_lifeline = options.stdin_lifeline.then(watch_stdin);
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
    log("node runtime disabled (--no-node): pure-Rust mode active; unmatched routes answer 404");

    let app = Arc::new(App::from_env(&options, &policy));
    {
        let data_root = app.data_root.clone();
        let package_root = app.package_root.clone();
        let _ = tokio::task::spawn_blocking(move || {
            crate::app::runtime_security::secure_runtime_data(&data_root, &package_root);
        })
        .await;
    }
    let current_exe = std::env::current_exe().ok();
    match multicc_core::desktop_guard::install_and_shim_own_path_with_gateway(
        &app.data_root,
        current_exe.as_deref(),
    ) {
        Some(bin) => {
            let hook_state =
                if multicc_core::desktop_guard::hook_wrapper_path(&app.data_root).is_some() {
                    "PreToolUse hook armed"
                } else {
                    "PreToolUse hook unavailable"
                };
            log(&format!(
                "desktop guard active: {} precedes PATH (ZDOTDIR + {hook_state}) for every session child",
                bin.display()
            ));
        }
        None => log("desktop guard unavailable: session PATH left untouched"),
    }
    multicc_core::relay_observability::init(&app.data_root.join("logs"));
    // Pure-Rust mode owns the access token, shutdown flag, revision and
    // WS-ticket table locally. Without ACCESS_TOKEN the runtime runs in
    // tokenless loopback-only mode (non-local peers are rejected by http_gate).
    // An unrepresentable token installs no runtime so auth-gated routes fail
    // closed with 503 `auth_runtime_unavailable`.
    app.host_lifecycle.remember_dotenv_keys(dotenv_keys);
    match app
        .auth
        .initialize_native(&app.data_root, std::env::var("ACCESS_TOKEN").ok())
    {
        Ok(true) => log("authentication runtime owned locally (--no-node)"),
        Ok(false) => log(
            "no ACCESS_TOKEN configured: authentication runtime owned locally in loopback-only mode",
        ),
        Err(error) => log(&format!(
            "cannot install the local authentication runtime: {error}; auth-gated routes answer 503 auth_runtime_unavailable"
        )),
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
    let orchestration_worker = {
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
            Ok(worker) => worker,
            Err(error) => {
                log(&format!("cannot start native orchestration: {error}"));
                return 1;
            }
        }
    };
    let remote_dispatch_worker = tokio::spawn(crate::app::cross_machine_dispatch::recover_remote(
        Arc::downgrade(&app),
    ));
    let background_worker =
        match crate::app::orchestration_routes::background_delivery::start(&app).await {
            Ok(worker) => worker,
            Err(error) => {
                log(&format!("cannot start native background delivery: {error}"));
                return 1;
            }
        };
    let aux_worker = app
        .aux_jobs
        .get()
        .map(|rt| tokio::spawn(rt.clone().run(app.clone())));
    let classify_scan_worker = crate::app::turn_classify::start_periodic_scan(app.clone());
    let message_search_worker = crate::app::message_search_worker::start(app.clone());
    let cron_worker = {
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
        tokio::spawn(crate::app::cron_runtime::run(app.clone(), records))
    };
    let trigger_worker = tokio::spawn(crate::app::trigger_scheduler::run_trigger_loop(Arc::clone(
        &app,
    )));
    let writer_reaper_worker = tokio::spawn(crate::ws_chat_native::run_dead_writer_reaper(
        Arc::clone(&app),
    ));
    let account_worker = crate::app::account_routes::start_refresh(&app);
    let orphan_worker = Arc::new(crate::app::directory_list::OrphanScanner::default())
        .start(app.clone(), crate::app::task_routes::task_worktree_paths);
    let docs_probe_worker = tokio::spawn(crate::app::docs_memory_routes::run_service_probes(
        app.clone(),
    ));
    let channel_worker = crate::app::resident_channels::start(&app, port).await;
    let plugin_catalog_worker = tokio::spawn(crate::app::plugins::catalog::run(app.clone()));
    let archive_worker = (!options.ephemeral_loopback).then(|| {
        tokio::spawn(crate::app::air_routes::native::run_archive_inactive_loop(
            app.clone(),
        ))
    });
    let maintenance_workers = crate::app::maintenance::start(Arc::clone(&app));
    let extra_maintenance_workers = (!options.ephemeral_loopback)
        .then(|| crate::app::maintenance_extra::start_extra_workers(Arc::clone(&app)));
    let tunnel_monitor_worker = (!options.ephemeral_loopback).then(|| {
        tokio::spawn(crate::app::tunnel_settings::run_monitor_loop(Arc::clone(
            &app,
        )))
    });
    let skill_sync_worker = (!options.ephemeral_loopback).then(|| {
        tokio::spawn(crate::app::skill_sync_native::run_periodic_loop(
            Arc::clone(&app),
        ))
    });
    let pricing_worker =
        (!options.ephemeral_loopback).then(|| crate::app::quota_routes::start_pricing(&app));
    let lan_discovery_handle = if !options.ephemeral_loopback {
        crate::lan_discovery::start_with_host(Arc::clone(&app), &policy.host, port).await
    } else {
        None
    };
    if !options.ephemeral_loopback {
        crate::ws_tls::warmup();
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
    // One supervisor for the front door's own `multicc-remote` child.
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
    let mut signals = match Signals::new() {
        Ok(signals) => signals,
        Err(error) => {
            log(&format!("cannot install signal handlers: {error}"));
            return 1;
        }
    };
    let power_worker = app.power.start().await;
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
                        let upstream = UpstreamHandle::new(peer, local);
                        let router = router.clone();
                        tokio::spawn(async move {
                            let _ = stream.set_nodelay(true);
                            serve_connection(stream, router, upstream).await;
                        });
                    }
                    Err(error) => {
                        log(&format!("accept failed: {error}"));
                        tokio::time::sleep(ACCEPT_RETRY).await;
                    }
                }
            }
            _ = app.host_lifecycle.wait(), if !shutting_down => {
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
                            app.auth.begin_shutdown();
                            log("stop signal received; no node to stop");
                        }
                        exit_code = Some(0);
                    }
                }
            }
            outcome = parent_gone(&mut parent_lifeline) => {
                parent_lifeline = None;
                if !shutting_down {
                    shutting_down = true;
                    app.host_lifecycle.begin_shutdown();
                    app.host_lifecycle.response_grace().await;
                    app.auth.begin_shutdown();
                    match outcome {
                        LifelineExit::Eof => {
                            log("stdin closed by our parent; no node to stop");
                        }
                        LifelineExit::ReadError {
                            kind,
                            raw_os_error,
                            message,
                        } => {
                            log(&format!(
                                "stdin closed by our parent; no node to stop (read error: kind={kind:?}, os={raw_os_error:?}, detail={message})"
                            ));
                        }
                    }
                }
                exit_code = Some(0);
            }
        }
        if exit_code.is_some() {
            break;
        }
    }

    if let Some((stop, worker)) = power_worker {
        let _ = stop.send(());
        let _ = worker.await;
    }
    app.host_doctors.shutdown().await;
    app.voice_native.shutdown().await;
    classify_scan_worker.abort();
    let _ = classify_scan_worker.await;
    message_search_worker.abort();
    let _ = message_search_worker.await;
    if let Some(worker) = aux_worker {
        worker.abort();
        let _ = worker.await;
    }
    background_worker.abort();
    let _ = background_worker.await;
    remote_dispatch_worker.abort();
    let _ = remote_dispatch_worker.await;
    cron_worker.abort();
    let _ = cron_worker.await;
    trigger_worker.abort();
    let _ = trigger_worker.await;
    writer_reaper_worker.abort();
    let _ = writer_reaper_worker.await;
    if !app.native_chat.drain(&app).await {
        log("native chat writers still require exit verification");
    }
    orchestration_worker.abort();
    let _ = orchestration_worker.await;
    account_worker.abort();
    let _ = account_worker.await;
    orphan_worker.abort();
    let _ = orphan_worker.await;
    docs_probe_worker.abort();
    let _ = docs_probe_worker.await;
    plugin_catalog_worker.abort();
    let _ = plugin_catalog_worker.await;
    if let Some(worker) = archive_worker {
        worker.abort();
        let _ = worker.await;
    }
    maintenance_workers.stop().await;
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
    channel_worker.stop().await;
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

fn load_dotenv(path: &Path) -> Vec<String> {
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    multicc_core::dotenv::apply_to_process_env(&text)
        .into_iter()
        .map(|(key, _)| key)
        .collect()
}

#[cfg(windows)]
fn prepare_windows_path() {
    let local_app_data = std::env::var("LOCALAPPDATA").ok().filter(|v| !v.is_empty());
    let app_data = std::env::var("APPDATA").ok().filter(|v| !v.is_empty());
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
    let discovered =
        multicc_core::windows_tools::discover_tools(&multicc_core::windows_tools::DiscoveryInput {
            local_app_data,
            app_data,
            git_install_paths,
            appx_packages: multicc_cli_bridges::windows_registry::openai_appx_packages(),
        });
    let current_path = std::env::var_os("PATH").unwrap_or_default();
    let mut entries: Vec<std::path::PathBuf> = std::env::split_paths(&current_path).collect();
    let mut changed = false;
    let mut push_dir = |candidate: std::path::PathBuf| {
        let skip = {
            let dir_str = candidate.to_string_lossy();
            dir_str.is_empty()
                || entries
                    .iter()
                    .any(|existing| existing.to_string_lossy().eq_ignore_ascii_case(&dir_str))
        };
        if !skip {
            entries.push(candidate);
            changed = true;
        }
    };
    for dir in discovered.path_dirs {
        push_dir(std::path::PathBuf::from(dir));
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

/// Listen backlog matching historical server behavior (std's default is 128).
const LISTEN_BACKLOG: u32 = 511;

fn bind_public(host: &str, port: u16) -> io::Result<TcpListener> {
    // Both launchers connect to 127.0.0.1 for localhost. On IPv6-first
    // systems getaddrinfo may otherwise pick ::1 and strand the ready probe.
    let host = if host == "localhost" {
        "127.0.0.1"
    } else {
        host
    };
    let mut last_error = None;
    for address in (host, port).to_socket_addrs()? {
        let attempt = || -> io::Result<TcpListener> {
            let socket = if address.is_ipv4() {
                TcpSocket::new_v4()?
            } else {
                TcpSocket::new_v6()?
            };
            #[cfg(unix)]
            socket.set_reuseaddr(true)?;
            socket.bind(address)?;
            socket.listen(LISTEN_BACKLOG)
        };
        match attempt() {
            Ok(listener) => return Ok(listener),
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error
        .unwrap_or_else(|| io::Error::new(io::ErrorKind::AddrNotAvailable, "no address to bind")))
}

#[derive(Debug, PartialEq, Eq)]
enum LifelineExit {
    Eof,
    ReadError {
        kind: io::ErrorKind,
        raw_os_error: Option<i32>,
        message: String,
    },
}

/// `--stdin-lifeline`: a blocking reader thread that reports EOF once. The
/// bytes themselves mean nothing.
///
/// On Unix, fd 0 is duplicated onto a private `FD_CLOEXEC` descriptor and
/// original fd 0 is redirected to `/dev/null` synchronously before returning,
/// so no child process spawned later can inherit or toggle `O_NONBLOCK` on the
/// lifeline pipe's open file description.
fn watch_stdin() -> tokio::sync::oneshot::Receiver<LifelineExit> {
    let (gone, receiver) = tokio::sync::oneshot::channel();
    #[cfg(unix)]
    let isolated = isolate_stdin_lifeline();
    std::thread::spawn(move || {
        #[cfg(unix)]
        let outcome = match isolated {
            Ok(file) => {
                use std::os::unix::io::AsRawFd;
                let fd = file.as_raw_fd();
                wait_for_stdin_eof(file, || wait_for_fd_readable(fd), log)
            }
            Err(error) => {
                log(&format!(
                    "stdin lifeline isolation failed ({error}); falling back to stdio"
                ));
                let stdin = io::stdin();
                wait_for_stdin_eof(
                    stdin.lock(),
                    || std::thread::sleep(Duration::from_millis(50)),
                    log,
                )
            }
        };
        #[cfg(not(unix))]
        let outcome = {
            let stdin = io::stdin();
            wait_for_stdin_eof(
                stdin.lock(),
                || std::thread::sleep(Duration::from_millis(50)),
                log,
            )
        };
        let _ = gone.send(outcome);
    });
    receiver
}

#[cfg(unix)]
fn duplicate_cloexec_lifeline(source_fd: std::os::unix::io::RawFd) -> io::Result<std::fs::File> {
    use std::os::unix::io::FromRawFd;
    // Duplicate onto a private descriptor >= 3 with FD_CLOEXEC atomically set.
    let duplicated = unsafe { libc::fcntl(source_fd, libc::F_DUPFD_CLOEXEC, 3) };
    if duplicated < 0 {
        return Err(io::Error::last_os_error());
    }
    let file = unsafe { std::fs::File::from_raw_fd(duplicated) };
    clear_nonblocking(duplicated);
    Ok(file)
}

#[cfg(unix)]
fn isolate_stdin_lifeline() -> io::Result<std::fs::File> {
    use std::os::unix::io::AsRawFd;
    let file = duplicate_cloexec_lifeline(libc::STDIN_FILENO)?;
    if let Ok(devnull) = std::fs::File::open("/dev/null") {
        unsafe {
            let _ = libc::dup2(devnull.as_raw_fd(), libc::STDIN_FILENO);
        }
    }
    Ok(file)
}

#[cfg(unix)]
fn clear_nonblocking(fd: std::os::unix::io::RawFd) -> bool {
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags < 0 || flags & libc::O_NONBLOCK == 0 {
            return false;
        }
        libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK) == 0
    }
}

#[cfg(unix)]
fn wait_for_fd_readable(fd: std::os::unix::io::RawFd) {
    // First attempt to restore blocking mode; then block in poll(2) so even if
    // another process keeps O_NONBLOCK set we never busy-wait on a timer.
    let _ = clear_nonblocking(fd);
    let mut pfd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        let rc = unsafe { libc::poll(&mut pfd, 1, -1) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        return;
    }
}

/// Block until the stdin lifeline actually reaches EOF.
///
/// A read can fail transiently: `Interrupted` when a signal is delivered while
/// the thread is blocked in `read(2)`, or `WouldBlock` if the descriptor was
/// switched to non-blocking mode. Treating those as EOF makes the gateway exit
/// cleanly while its parent is still alive, which the desktop shell then
/// mistakes for a requested restart. Only `Ok(0)` proves the parent is gone.
fn wait_for_stdin_eof<R, F, L>(
    mut reader: R,
    mut on_would_block: F,
    mut on_notice: L,
) -> LifelineExit
where
    R: io::Read,
    F: FnMut(),
    L: FnMut(&str),
{
    let mut buffer = [0u8; 256];
    let mut logged_interrupted = false;
    let mut logged_would_block = false;
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => return LifelineExit::Eof,
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                if !logged_interrupted {
                    logged_interrupted = true;
                    on_notice("stdin lifeline interrupted (EINTR); continuing to wait");
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                if !logged_would_block {
                    logged_would_block = true;
                    on_notice(
                        "stdin lifeline returned WouldBlock; restoring blocking wait until EOF",
                    );
                }
                on_would_block();
            }
            Err(error) => {
                return LifelineExit::ReadError {
                    kind: error.kind(),
                    raw_os_error: error.raw_os_error(),
                    message: error.to_string(),
                };
            }
        }
    }
}

async fn parent_gone(
    lifeline: &mut Option<tokio::sync::oneshot::Receiver<LifelineExit>>,
) -> LifelineExit {
    match lifeline {
        Some(receiver) => receiver.await.unwrap_or(LifelineExit::Eof),
        None => std::future::pending().await,
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    #[tokio::test]
    async fn localhost_listener_matches_desktop_probe() {
        let listener = bind_public("localhost", 0).unwrap();
        assert_eq!(listener.local_addr().unwrap().ip().to_string(), "127.0.0.1");
    }

    struct ScriptedReader {
        steps: Arc<Mutex<VecDeque<io::Result<usize>>>>,
        calls: Arc<AtomicUsize>,
    }

    impl io::Read for ScriptedReader {
        fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.steps
                .lock()
                .expect("steps lock")
                .pop_front()
                .expect("read past final step")
        }
    }

    fn scripted(
        steps: impl IntoIterator<Item = io::Result<usize>>,
    ) -> (ScriptedReader, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        (
            ScriptedReader {
                steps: Arc::new(Mutex::new(steps.into_iter().collect())),
                calls: Arc::clone(&calls),
            },
            calls,
        )
    }

    #[test]
    fn stdin_lifeline_ignores_interrupted_and_wouldblock_until_eof() {
        let (reader, calls) = scripted([
            Ok(1),
            Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "signal interrupted read",
            )),
            Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "second interrupted read",
            )),
            Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "pipe is non-blocking",
            )),
            Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "still non-blocking",
            )),
            Ok(0),
        ]);

        let mut would_block_waits = 0usize;
        let mut notices = Vec::new();
        let outcome = wait_for_stdin_eof(
            reader,
            || would_block_waits += 1,
            |msg| notices.push(msg.to_string()),
        );

        assert_eq!(outcome, LifelineExit::Eof);
        assert_eq!(calls.load(Ordering::SeqCst), 6);
        assert_eq!(would_block_waits, 2);
        // Each transient class is logged at most once to avoid log spam.
        assert_eq!(notices.len(), 2);
    }

    #[test]
    fn stdin_lifeline_stops_on_other_read_errors() {
        let (reader, calls) = scripted([Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed"))]);

        let outcome = wait_for_stdin_eof(reader, || {}, |_| {});

        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(matches!(
            outcome,
            LifelineExit::ReadError {
                kind: io::ErrorKind::BrokenPipe,
                ..
            }
        ));
    }

    #[cfg(unix)]
    #[test]
    fn unix_lifeline_isolates_cloexec_fd_and_survives_nonblocking_until_eof() {
        use std::os::unix::io::{AsRawFd, FromRawFd};

        let mut fds = [0 as libc::c_int; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let original_read = unsafe { std::fs::File::from_raw_fd(fds[0]) };
        let write_end = unsafe { std::fs::File::from_raw_fd(fds[1]) };

        // Simulate a child process toggling O_NONBLOCK on the shared pipe read end.
        let flags = unsafe { libc::fcntl(original_read.as_raw_fd(), libc::F_GETFL) };
        assert!(flags >= 0);
        assert_eq!(
            unsafe {
                libc::fcntl(
                    original_read.as_raw_fd(),
                    libc::F_SETFL,
                    flags | libc::O_NONBLOCK,
                )
            },
            0
        );

        let isolated = duplicate_cloexec_lifeline(original_read.as_raw_fd()).expect("dup cloexec");
        let isolated_fd = isolated.as_raw_fd();
        let fd_flags = unsafe { libc::fcntl(isolated_fd, libc::F_GETFD) };
        assert_ne!(
            fd_flags & libc::FD_CLOEXEC,
            0,
            "lifeline fd must be CLOEXEC"
        );
        let status_flags = unsafe { libc::fcntl(isolated_fd, libc::F_GETFL) };
        assert_eq!(
            status_flags & libc::O_NONBLOCK,
            0,
            "O_NONBLOCK should be cleared on isolated lifeline fd"
        );
        // Closing the original descriptor (as dup2(/dev/null, 0) does) must not close the lifeline.
        drop(original_read);

        // Re-enable O_NONBLOCK to verify wait_for_fd_readable blocks cleanly until real EOF.
        assert_eq!(
            unsafe { libc::fcntl(isolated_fd, libc::F_SETFL, status_flags | libc::O_NONBLOCK) },
            0
        );

        let (tx, rx) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            let outcome =
                wait_for_stdin_eof(isolated, || wait_for_fd_readable(isolated_fd), |_| {});
            let _ = tx.send(outcome);
        });

        // Must stay blocked while the parent still holds the write end open.
        assert!(
            rx.recv_timeout(Duration::from_millis(80)).is_err(),
            "lifeline must not fire while write end is still open"
        );

        drop(write_end);
        let outcome = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("lifeline should finish after write end closes");
        assert_eq!(outcome, LifelineExit::Eof);
        handle.join().expect("lifeline thread join");
    }
}

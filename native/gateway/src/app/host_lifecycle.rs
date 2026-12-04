//! Restart RPC admission. The process that already holds the stdin lifeline
//! continues to own respawn and the port after the gateway drains.
use super::{express, App};
use axum::{body::Body, http::Response};
use multicc_core::{host_ops_routes::Route, restart_process::ProcessObserver, state_file};
use serde_json::{json, Value};
use std::{
    io,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, OnceLock,
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, BufReader},
    process::Command,
    sync::Notify,
    time::{self, Instant},
};

#[derive(Default)]
pub(crate) struct Lifecycle {
    lifeline: bool,
    desktop: bool,
    desktop_shell: bool,
    standalone: Option<PathBuf>,
    ending: AtomicBool,
    reserved: AtomicBool,
    exit: OnceLock<Instant>,
    dotenv_keys: OnceLock<Vec<String>>,
    changed: Notify,
}

impl Lifecycle {
    pub(crate) fn new(lifeline: bool) -> Self {
        let enabled = |name| std::env::var(name).as_deref() == Ok("1");
        let desktop = std::env::var("MULTICC_DESKTOP")
            .is_ok_and(|value| multicc_core::network_policy::env_enabled(&value));
        Self {
            lifeline,
            desktop,
            desktop_shell: desktop && enabled("MULTICC_DESKTOP_SHELL"),
            standalone: std::env::var_os("MULTICC_STANDALONE_HOME")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from),
            ..Self::default()
        }
    }

    pub(crate) fn begin_shutdown(&self) {
        self.ending.store(true, Ordering::Release);
    }

    pub(crate) fn remember_dotenv_keys(&self, keys: Vec<String>) {
        let _ = self.dotenv_keys.set(keys);
    }

    pub(super) fn pending(&self) -> bool {
        self.ending.load(Ordering::Acquire) || self.reserved.load(Ordering::Acquire)
    }

    pub(crate) async fn response_grace(&self) {
        if self.reserved.load(Ordering::Acquire) {
            let _ = time::timeout(Duration::from_millis(500), self.wait()).await;
        }
    }

    fn schedule(&self) {
        // The acknowledgement is written by the existing HTTP connection
        // while the listener remains open for duplicate requests.
        if self
            .exit
            .set(Instant::now() + Duration::from_millis(250))
            .is_ok()
        {
            self.changed.notify_one();
        }
    }

    pub(crate) async fn wait(&self) {
        loop {
            if let Some(&at) = self.exit.get() {
                time::sleep_until(at).await;
                return;
            }
            self.changed.notified().await;
        }
    }

    fn owner(&self, port: u16) -> Option<Owner> {
        if !self.desktop || !self.lifeline {
            return None;
        }
        if self.desktop_shell {
            return parent_pid().filter(|pid| alive(*pid)).map(Owner::Desktop);
        }
        let home = self.standalone.as_ref()?;
        let raw = std::fs::read(home.join("desktop-runtime.json")).ok()?;
        let runtime: Value = serde_json::from_slice(&raw).ok()?;
        if runtime["pid"] != std::process::id() || runtime["port"] != port {
            return None;
        }
        let pid = u32::try_from(runtime["launcherPid"].as_u64()?).ok()?;
        let claimed: u32 = std::fs::read_to_string(home.join("standalone-launcher.pid"))
            .ok()?
            .trim()
            .parse()
            .ok()?;
        (claimed == pid && parent_pid() == Some(pid) && alive(pid)).then(|| Owner::Standalone {
            home: home.clone(),
            pid,
        })
    }
}

enum Owner {
    Desktop(u32),
    Standalone { home: PathBuf, pid: u32 },
}

impl Owner {
    fn mode(&self) -> &'static str {
        match self {
            Self::Desktop(_) => "desktop",
            Self::Standalone { .. } => "standalone",
        }
    }

    fn pid(&self) -> u32 {
        match self {
            Self::Desktop(pid) | Self::Standalone { pid, .. } => *pid,
        }
    }

    fn stop(&self) -> io::Result<()> {
        if let Self::Standalone { home, pid } = self {
            // This is the existing supervisor's stop protocol. It observes
            // only its own PID and removes the marker when it releases ownership.
            write_marker(&home.join("standalone-launcher.stop"), &pid.to_string())?;
        }
        Ok(())
    }

    fn restart(&self, root: &Path, port: u16, generation: &str) -> io::Result<()> {
        if matches!(self, Self::Standalone { .. }) {
            write_marker(&root.join(".restart-port"), &format!("{generation}:{port}"))?;
        }
        // Publish the commit marker last. The launcher accepts a target port
        // only when its tag equals the generation.
        write_marker(&root.join(".restart-generation"), generation)
    }
}

fn write_marker(path: &Path, text: &str) -> io::Result<()> {
    match state_file::write_bytes_atomic_traced(path, text.as_bytes(), 0o600, 0o700) {
        Ok(()) => Ok(()),
        Err(failure)
            if matches!(
                failure.stage,
                state_file::WriteStage::ChmodTarget
                    | state_file::WriteStage::OpenDirectory
                    | state_file::WriteStage::FsyncDirectory
            ) && std::fs::read_to_string(path).is_ok_and(|published| published == text) =>
        {
            Ok(())
        }
        Err(failure) => Err(failure.error),
    }
}

fn alive(pid: u32) -> bool {
    ProcessObserver::open(pid)
        .and_then(|owner| owner.exited())
        .is_ok_and(|exited| !exited)
}

async fn source_restart(app: &App, port: u16, mode: &str, generation: &str) -> io::Result<u32> {
    let gateway = std::env::current_exe()?;
    let binary = gateway.with_file_name(if cfg!(windows) {
        "restart-supervisor.exe"
    } else {
        "restart-supervisor"
    });
    let logs = app.data_root.join("logs");
    tokio::fs::create_dir_all(&logs).await?;
    let log_path = logs.join("restart-supervisor.log");
    let log = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .await?
        .into_std()
        .await;
    let generation_file = app.data_root.join(".restart-generation");
    let config = json!({"mode":mode,"old_pid":std::process::id(),"port":port,
        "current_port":port,"probe_host":app.bind_host,"verify_initial":true,
        "generation":generation,"generation_file":generation_file,
        "lock_file":app.data_root.join(".restart-supervisor.lock"),"cwd":app.package_root,
        "gateway":gateway,"node":"","log_path":log_path,"no_node":true});
    let mut command = Command::new(binary);
    command
        .env("MULTICC_RESTART_CONFIG", config.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(log);
    if let Some(keys) = app.host_lifecycle.dotenv_keys.get() {
        for key in keys {
            if key != "MULTICC_RESTART_CONFIG" {
                command.env_remove(key);
            }
        }
    }
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(windows)]
    command.creation_flags(0x0800_0200);
    let mut child = command.spawn()?;
    let pid = child
        .id()
        .ok_or_else(|| io::Error::other("missing restart supervisor PID"))?;
    let mut stdout = BufReader::new(
        child
            .stdout
            .take()
            .expect("piped restart supervisor stdout"),
    );
    let mut ready = [0; b"READY NO_NODE\n".len()];
    if matches!(
        time::timeout(Duration::from_secs(10), stdout.read_exact(&mut ready)).await,
        Ok(Ok(_))
    ) && &ready == b"READY NO_NODE\n"
    {
        // A detached reaper owns the handle. Dropping the runtime must leave
        // the existing restart supervisor alive after we release the port.
        tokio::spawn(async move {
            let _ = child.wait().await;
        });
        return Ok(pid);
    }
    let _ = child.kill().await;
    if tokio::fs::read_to_string(&generation_file)
        .await
        .is_ok_and(|value| value == generation)
    {
        let _ = tokio::fs::remove_file(generation_file).await;
    }
    Err(io::Error::other(
        "restart supervisor did not acknowledge native mode",
    ))
}

#[cfg(unix)]
fn parent_pid() -> Option<u32> {
    // SAFETY: getppid takes no arguments and does not mutate process state.
    u32::try_from(unsafe { libc::getppid() })
        .ok()
        .filter(|pid| *pid > 1)
}

#[cfg(windows)]
fn parent_pid() -> Option<u32> {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, INVALID_HANDLE_VALUE},
        System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
            TH32CS_SNAPPROCESS,
        },
    };
    // SAFETY: initialize the documented structure, keep it live during the
    // iteration and close the snapshot on every successful acquisition.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = Process32FirstW(snapshot, &mut entry);
        let mut parent = None;
        while ok != 0 {
            if entry.th32ProcessID == std::process::id() {
                parent = Some(entry.th32ParentProcessID);
                break;
            }
            ok = Process32NextW(snapshot, &mut entry);
        }
        CloseHandle(snapshot);
        parent.filter(|pid| *pid > 1)
    }
}

#[cfg(not(any(unix, windows)))]
fn parent_pid() -> Option<u32> {
    None
}

fn error(
    ctx: &express::RequestCtx,
    status: u16,
    message: &str,
    code: Option<&str>,
) -> Response<Body> {
    let mut value = json!({"error":message});
    if let Some(code) = code {
        value["code"] = json!(code);
    }
    if matches!(status, 404 | 503) {
        value["requestId"] = json!(ctx.ids.0);
    }
    express::json(ctx, status, &value, &[])
}

pub(super) async fn handle(
    app: &Arc<App>,
    route: Route,
    ctx: &express::RequestCtx,
    body: &Value,
    shutting_down: bool,
) -> Option<Response<Body>> {
    let desktop_stop = route == Route::DesktopShutdown;
    if route != Route::Restart && !desktop_stop {
        return None;
    }
    let lifecycle = &app.host_lifecycle;
    if desktop_stop && !lifecycle.desktop {
        return Some(error(ctx, 404, "not found", None));
    }
    if shutting_down || lifecycle.pending() {
        let message = if desktop_stop {
            "shutdown already in progress"
        } else {
            "restart already in progress"
        };
        return Some(error(ctx, 409, message, None));
    }

    let port = app.public_port();
    let mut target = port;
    if !desktop_stop {
        if let Some(requested) = body.get("port") {
            let value = requested
                .as_f64()
                .filter(|n| n.fract() == 0.0 && (1.0..=65535.0).contains(n));
            let Some(value) = value else {
                return Some(error(
                    ctx,
                    400,
                    "invalid restart port",
                    Some("RESTART_PORT_INVALID"),
                ));
            };
            target = value as u16;
        }
        if body
            .get("expectedPid")
            .is_some_and(|expected| expected.as_f64() != Some(f64::from(std::process::id())))
        {
            return Some(error(
                ctx,
                409,
                "gateway identity changed",
                Some("RESTART_IDENTITY_CHANGED"),
            ));
        }
    }

    let owner = lifecycle.owner(port);
    let orphaned_desktop = desktop_stop && lifecycle.desktop_shell && lifecycle.lifeline;
    if lifecycle.desktop && owner.is_none() && !orphaned_desktop {
        return Some(if desktop_stop {
            error(ctx, 404, "not found", None)
        } else {
            error(
                ctx,
                503,
                "restart could not be scheduled",
                Some("RESTART_UNWIRED"),
            )
        });
    }
    if target != port && !matches!(owner, Some(Owner::Standalone { .. })) {
        return Some(error(
            ctx,
            503,
            "restart could not be scheduled",
            Some("RESTART_PORT_UNSUPPORTED"),
        ));
    }
    if target != port {
        let host = app.bind_host.clone();
        let free = tokio::task::spawn_blocking(move || {
            std::net::TcpListener::bind((host.as_str(), target)).is_ok()
        })
        .await
        .unwrap_or(false);
        if !free {
            return Some(error(
                ctx,
                503,
                "restart could not be scheduled",
                Some("RESTART_SCHEDULE_FAILED"),
            ));
        }
    }

    let active = if desktop_stop {
        0
    } else {
        app.native_chat.active_turns().await
    };
    let generation = if desktop_stop {
        String::new()
    } else {
        let mut entropy = [0; 24];
        if getrandom::fill(&mut entropy).is_err() {
            return Some(error(
                ctx,
                503,
                "restart could not be scheduled",
                Some("RESTART_SCHEDULE_FAILED"),
            ));
        }
        entropy.iter().map(|byte| format!("{byte:02x}")).collect()
    };
    if lifecycle.pending() || lifecycle.reserved.swap(true, Ordering::AcqRel) {
        return Some(error(ctx, 409, "restart already in progress", None));
    }
    let app = app.clone();
    // Admission survives an HTTP client dropping its connection while the
    // marker or supervisor handshake is being committed.
    let committed = tokio::spawn(async move {
        let outcome = if let Some(owner) = owner {
            let data = app.data_root.clone();
            let tag = generation.clone();
            tokio::task::spawn_blocking(move || {
                if desktop_stop {
                    owner.stop()?;
                } else {
                    owner.restart(&data, target, &tag)?;
                }
                Ok::<_, io::Error>((owner.mode(), owner.pid()))
            })
            .await
            .ok()
            .and_then(Result::ok)
        } else if orphaned_desktop {
            // Electron's reclaim path can request local shutdown after the
            // old shell is gone. There is no launcher marker to write.
            Some(("desktop", 0))
        } else {
            let mode = if std::env::var("MULTICC_SOURCE_FOREGROUND").as_deref() == Ok("1") {
                "source"
            } else {
                "background"
            };
            source_restart(&app, target, mode, &generation)
                .await
                .ok()
                .map(|pid| (mode, pid))
        };
        let Some((mode, pid)) = outcome else {
            app.host_lifecycle.reserved.store(false, Ordering::Release);
            return None;
        };
        app.host_lifecycle.schedule();
        Some(if desktop_stop {
            json!({"ok":true,"status":"shutting-down"})
        } else {
            json!({"ok":true,"status":"scheduled","activeStreaming":active,"mode":mode,
                "restartId":generation,"supervisorPid":pid})
        })
    })
    .await;
    Some(match committed {
        Ok(Some(reply)) => express::json(ctx, 202, &reply, &[]),
        _ => error(
            ctx,
            503,
            "restart could not be scheduled",
            Some("RESTART_SCHEDULE_FAILED"),
        ),
    })
}

//! Noninteractive host repair commands. The API exposes one job and a bounded
//! UTF-16 output cursor, independent of the interactive session terminals.
use std::collections::VecDeque;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};
use tokio::sync::watch;

const JOB_TIMEOUT: Duration = Duration::from_secs(600);
const OUTPUT_LIMIT: usize = 262_144;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum JobPhase {
    Running,
    Stopping,
    Finished,
}

struct Job {
    id: u64,
    command: String,
    started: Instant,
    elapsed: Option<u64>,
    dropped: u64,
    output: VecDeque<u16>,
    exit_code: Option<i32>,
    timed_out: bool,
    stopped: bool,
    error: Option<String>,
    state: watch::Sender<JobPhase>,
}

impl Job {
    fn append(&mut self, chunk: &str) {
        self.output.extend(chunk.encode_utf16());
        let cut = self.output.len().saturating_sub(OUTPUT_LIMIT);
        self.output.drain(..cut);
        self.dropped = self.dropped.saturating_add(cut as u64);
    }

    fn duration_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    fn snapshot(&self, offset: u64) -> Value {
        let start = offset.saturating_sub(self.dropped) as usize;
        let units = self.output.iter().skip(start).copied().collect::<Vec<_>>();
        json!({
            "id":self.id,
            "command":self.command,
            "running":*self.state.borrow() != JobPhase::Finished,
            "exitCode":self.exit_code,
            "timedOut":self.timed_out,
            "stopped":self.stopped,
            "error":self.error,
            "durationMs":self.elapsed.unwrap_or_else(|| self.duration_ms()),
            "total":self.dropped.saturating_add(self.output.len() as u64),
            "skipped":self.dropped.saturating_sub(offset),
            "chunk":String::from_utf16_lossy(&units),
        })
    }

    fn stop(&mut self) {
        if *self.state.borrow() != JobPhase::Finished {
            self.stopped = true;
            self.state.send_replace(JobPhase::Stopping);
        }
    }

    fn finish(&mut self, result: io::Result<std::process::ExitStatus>) {
        match result {
            Ok(status) => self.exit_code = status.code(),
            Err(error) => {
                let message = error.to_string();
                self.append(&format!("\n{message}\n"));
                self.error = Some(message);
            }
        }
        self.elapsed = Some(self.duration_ms());
        self.state.send_replace(JobPhase::Finished);
    }
}

#[derive(Default)]
struct State {
    closed: bool,
    seq: u64,
    job: Option<Arc<Mutex<Job>>>,
}

#[derive(Default)]
pub struct OpsTerminal(Mutex<State>);

impl OpsTerminal {
    pub fn start(&self, body: &Value, home: &Path) -> (u16, Value) {
        let Some(command) = body["command"].as_str().filter(|command| {
            !command.trim().is_empty()
                && !command.contains('\0')
                && command.encode_utf16().count() <= 2000
        }) else {
            return (
                400,
                json!({"ok":false,"code":"INVALID_COMMAND",
                "message":"command must be a non-empty string of at most 2000 characters"}),
            );
        };
        let mut state = self.0.lock().unwrap();
        if state.closed {
            return (
                409,
                json!({"ok":false,"code":"OPS_SHUTTING_DOWN","message":"server is shutting down"}),
            );
        }
        if let Some(job) = &state.job {
            let job = job.lock().unwrap();
            if *job.state.borrow() != JobPhase::Finished {
                return (
                    409,
                    json!({"ok":false,"code":"OPS_BUSY",
                    "message":"a command is still running","job":job.snapshot(0)}),
                );
            }
        }
        state.seq = state.seq.saturating_add(1);
        let (status, watch) = watch::channel(JobPhase::Running);
        let mut job = Job {
            id: state.seq,
            command: command.to_owned(),
            started: Instant::now(),
            elapsed: None,
            dropped: 0,
            output: VecDeque::new(),
            exit_code: None,
            timed_out: false,
            stopped: false,
            error: None,
            state: status,
        };
        let spawn = shell(command, home);
        if let Err(error) = &spawn {
            job.finish(Err(io::Error::new(error.kind(), error.to_string())));
        }
        let info = job.snapshot(0);
        let job = Arc::new(Mutex::new(job));
        state.job = Some(Arc::clone(&job));
        if let Ok((child, group)) = spawn {
            tokio::spawn(run(child, group, watch, job));
        }
        (200, json!({"ok":true,"job":info}))
    }

    pub fn status(&self, from: u64) -> Value {
        let state = self.0.lock().unwrap();
        json!({"ok":true,"job":state.job.as_ref().map(|job| job.lock().unwrap().snapshot(from))})
    }

    pub fn stop(&self, from: u64) -> Value {
        let state = self.0.lock().unwrap();
        let snapshot = state.job.as_ref().map(|job| {
            let mut job = job.lock().unwrap();
            job.stop();
            job.snapshot(from)
        });
        json!({"ok":true,"job":snapshot})
    }

    pub async fn shutdown(&self) {
        let job = {
            let mut state = self.0.lock().unwrap();
            state.closed = true;
            state.job.clone()
        };
        if let Some(job) = job {
            let mut watch = {
                let mut job = job.lock().unwrap();
                job.stop();
                job.state.subscribe()
            };
            let _ = watch.wait_for(|phase| *phase == JobPhase::Finished).await;
        }
    }
}

#[cfg(unix)]
type Group = libc::pid_t;

#[cfg(windows)]
type Group = std::os::windows::io::OwnedHandle;

fn shell(source: &str, home: &Path) -> io::Result<(Child, Group)> {
    #[cfg(windows)]
    let mut command = {
        use std::os::windows::process::CommandExt;
        let mut command = Command::new("cmd.exe");
        // cmd.exe interprets its command tail itself, so standard argv quoting
        // would corrupt embedded double quotes and command operators.
        command.args(["/d", "/s", "/c"]);
        command.as_std_mut().raw_arg(format!("\"{source}\""));
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        command
    };
    #[cfg(unix)]
    let mut command = {
        use std::os::unix::process::CommandExt;
        let mut command = Command::new("/bin/sh");
        command.args(["-c", source]);
        unsafe {
            command.as_std_mut().pre_exec(|| {
                if libc::setsid() < 0 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        }
        command
    };
    command
        .current_dir(home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    let group = super::windows::job()?;
    let child = command.spawn()?;
    #[cfg(unix)]
    let group = child
        .id()
        .ok_or_else(|| io::Error::other("repair shell has no pid"))? as Group;
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
        let handle = child
            .raw_handle()
            .ok_or_else(|| io::Error::other("repair shell has no process handle"))?;
        if unsafe { AssignProcessToJobObject(group.as_raw_handle(), handle) } == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok((child, group))
}

async fn run(
    mut child: Child,
    group: Group,
    mut stop: watch::Receiver<JobPhase>,
    job: Arc<Mutex<Job>>,
) {
    let stdout = child.stdout.take().expect("repair output is piped");
    let stderr = child.stderr.take().expect("repair errors are piped");
    let mut out = tokio::spawn(collect(stdout, Arc::clone(&job)));
    let mut err = tokio::spawn(collect(stderr, Arc::clone(&job)));
    let result = tokio::select! {
        status = child.wait() => {
            let cleanup = terminate(&group, false).await;
            status.and_then(|status| cleanup.map(|()| status))
        }
        _ = async { let _ = stop.wait_for(|phase| *phase != JobPhase::Running).await; } => {
            stop_child(&mut child, &group).await
        }
        _ = tokio::time::sleep(JOB_TIMEOUT) => {
            job.lock().unwrap().timed_out = true;
            stop_child(&mut child, &group).await
        }
    };
    if tokio::time::timeout(Duration::from_secs(1), async {
        let _ = tokio::join!(&mut out, &mut err);
    })
    .await
    .is_err()
    {
        out.abort();
        err.abort();
    }
    job.lock().unwrap().finish(result);
}

async fn stop_child(child: &mut Child, group: &Group) -> io::Result<std::process::ExitStatus> {
    let cleanup = terminate(group, true).await;
    if cleanup.is_err() {
        let _ = child.start_kill();
    }
    let status = tokio::time::timeout(Duration::from_secs(3), child.wait()).await?;
    status.and_then(|status| cleanup.map(|()| status))
}

#[cfg(unix)]
async fn terminate(group: &Group, graceful: bool) -> io::Result<()> {
    super::unix::terminate_session(*group, graceful).await
}

#[cfg(windows)]
async fn terminate(group: &Group, _graceful: bool) -> io::Result<()> {
    super::windows::terminate_job(group)
}

async fn collect(mut input: impl AsyncRead + Unpin, job: Arc<Mutex<Job>>) {
    let mut bytes = [0; 8192];
    let mut pending = Vec::new();
    loop {
        let read = match input.read(&mut bytes).await {
            Ok(0) | Err(_) => break,
            Ok(count) => count,
        };
        pending.extend_from_slice(&bytes[..read]);
        let mut valid = 0;
        let mut remaining = pending.as_slice();
        while let Err(error) = std::str::from_utf8(remaining) {
            valid += error.valid_up_to();
            let Some(bad) = error.error_len() else { break };
            valid += bad;
            remaining = &pending[valid..];
        }
        if std::str::from_utf8(remaining).is_ok() {
            valid = pending.len();
        }
        job.lock()
            .unwrap()
            .append(&String::from_utf8_lossy(&pending[..valid]));
        pending.drain(..valid);
    }
    if !pending.is_empty() {
        job.lock()
            .unwrap()
            .append(&String::from_utf8_lossy(&pending));
    }
}

const PACKAGES: &[(&str, &str)] = &[
    ("dnf", "dnf install -y git"),
    ("yum", "yum install -y git"),
    ("apt", "apt-get update && apt-get install -y git"),
    ("apk", "apk add git"),
    ("pacman", "pacman -S --noconfirm git"),
    ("zypper", "zypper --non-interactive install git"),
    ("brew", "brew install git"),
    ("winget", "winget install --id Git.Git -e --source winget --accept-source-agreements --accept-package-agreements --silent --disable-interactivity"),
    ("choco", "choco install -y git"),
    ("scoop", "scoop install git"),
];

pub async fn environment(home: &Path) -> Value {
    let names = if cfg!(windows) {
        &["git", "winget", "choco", "scoop"][..]
    } else if cfg!(target_os = "macos") {
        &["git", "brew"][..]
    } else {
        &[
            "git", "dnf", "yum", "apt-get", "apk", "pacman", "zypper", "brew",
        ][..]
    };
    let located = tokio::task::spawn_blocking(move || {
        names
            .iter()
            .map(|name| (*name, find_in_path(name)))
            .collect::<Vec<_>>()
    })
    .await
    .unwrap_or_default();
    let git = located
        .iter()
        .find(|(name, _)| *name == "git")
        .and_then(|(_, path)| path.as_ref());
    let git = match git {
        Some(path)
            if cfg!(target_os = "macos")
                && path == Path::new("/usr/bin/git")
                && probe(Path::new("/usr/bin/xcode-select"), &["-p"], home)
                    .await
                    .is_none() =>
        {
            None
        }
        path => path,
    };
    let (version, name, email) = if let Some(git) = git {
        let version = probe(git, &["--version"], home).await;
        let version = version
            .as_deref()
            .and_then(|line| line.strip_prefix("git version "))
            .and_then(|line| line.split_whitespace().next())
            .map(str::to_owned);
        if version.is_some() {
            let (name, email) = tokio::join!(
                probe(git, &["config", "--get", "user.name"], home),
                probe(git, &["config", "--get", "user.email"], home),
            );
            (version, name, email)
        } else {
            (None, None, None)
        }
    } else {
        (None, None, None)
    };

    #[cfg(unix)]
    let (account, root, sudo) = {
        let uid = unsafe { libc::geteuid() };
        let (user, sudo) = tokio::join!(probe(Path::new("/usr/bin/id"), &["-un"], home), async {
            cfg!(target_os = "linux")
                && uid != 0
                && probe(Path::new("sudo"), &["-n", "true"], home)
                    .await
                    .is_some()
        });
        (json!({"user":user,"uid":uid,"sudo":sudo}), uid == 0, sudo)
    };
    #[cfg(windows)]
    let (account, root, sudo) = (Value::Null, false, false);

    let manager = located
        .iter()
        .find(|(name, path)| *name != "git" && path.is_some())
        .map(|(name, _)| if *name == "apt-get" { "apt" } else { *name });
    let mut install_runnable = false;
    let install = manager
        .and_then(|manager| PACKAGES.iter().find(|(name, _)| *name == manager))
        .map(|(manager, command)| {
            let privileged = ["dnf", "yum", "apt", "apk", "pacman", "zypper"].contains(manager);
            install_runnable = !privileged || root || sudo;
            if privileged && !root && sudo {
                command
                    .split(" && ")
                    .map(|piece| format!("sudo -n {piece}"))
                    .collect::<Vec<_>>()
                    .join(" && ")
            } else {
                (*command).to_owned()
            }
        });
    let mut fixes = Vec::new();
    if name.is_none() {
        fixes.push("git config --global user.name \"multicc\"");
    }
    if email.is_none() {
        fixes.push("git config --global user.email \"multicc@local\"");
    }
    let platform = if cfg!(windows) {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        std::env::consts::OS
    };
    json!({
        "ok":true,"platform":platform,
        "git":{"available":version.is_some(),"version":version},
        "identity":{"name":name,"email":email,"valid":name.is_some() && email.is_some()},
        "account":account,"packageManager":manager,
        "suggestions":{"gitInstall":install,"gitInstallRunnable":install_runnable,
            "identity":(!fixes.is_empty()).then(|| fixes.join(" && "))},
    })
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    #[cfg(windows)]
    let name = format!("{name}.exe");
    std::env::split_paths(&path)
        .map(|dir| dir.join(&name))
        .find(|path| {
            let Ok(stat) = path.metadata() else {
                return false;
            };
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                stat.is_file() && stat.permissions().mode() & 0o111 != 0
            }
            #[cfg(windows)]
            stat.is_file()
        })
}

async fn probe(program: &Path, args: &[&str], cwd: &Path) -> Option<String> {
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .kill_on_drop(true);
    let reply = tokio::time::timeout(Duration::from_secs(3), command.output())
        .await
        .ok()?
        .ok()?;
    if !reply.status.success() {
        return None;
    }
    Some(
        String::from_utf8_lossy(&reply.stdout)
            .trim()
            .lines()
            .next()
            .unwrap_or_default()
            .trim()
            .to_owned(),
    )
}

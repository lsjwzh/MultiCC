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
        if *self.state.borrow() == JobPhase::Finished {
            return;
        }
        self.output.extend(chunk.encode_utf16());
        let cut = self.output.len().saturating_sub(OUTPUT_LIMIT);
        self.output.drain(..cut);
        self.dropped = self.dropped.saturating_add(cut as u64);
    }

    fn duration_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    fn snapshot(&self, offset: u64) -> Value {
        let start = offset
            .saturating_sub(self.dropped)
            .min(self.output.len() as u64) as usize;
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

/// The App owns one command runner and independent installer job slots.
#[derive(Default)]
pub struct OpsTerminal {
    repair: JobRunner,
    pub(super) git_install: JobRunner,
    pub(super) agent_install: Arc<super::agent_install::AgentInstall>,
}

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
        match self
            .repair
            .launch(command, shell(command), home, home, JOB_TIMEOUT)
        {
            Ok(job) => (200, json!({"ok":true,"job":job.snapshot(0)})),
            Err(LaunchError::Busy(job)) => (
                409,
                json!({
                    "ok":false,"code":"OPS_BUSY","message":"a command is still running","job":job.snapshot(0)
                }),
            ),
            Err(LaunchError::Closed) => (
                409,
                json!({
                    "ok":false,"code":"OPS_SHUTTING_DOWN","message":"server is shutting down"
                }),
            ),
            Err(LaunchError::Spawn(job)) => (
                500,
                json!({
                    "ok":false,"code":"OPS_SPAWN_FAILED","job":job.snapshot(0)
                }),
            ),
        }
    }

    pub fn status(&self, from: u64) -> Value {
        json!({"ok":true,"job":self.repair.latest().map(|job| job.snapshot(from))})
    }

    pub fn stop(&self, from: u64) -> Value {
        let snapshot = self.repair.latest().map(|job| {
            let mut job = job.0.lock().unwrap();
            job.stop();
            job.snapshot(from)
        });
        json!({"ok":true,"job":snapshot})
    }

    pub async fn shutdown(&self) {
        tokio::join!(
            self.repair.shutdown(),
            self.git_install.shutdown(),
            self.agent_install.shutdown()
        );
    }
}

#[derive(Default)]
pub(super) struct JobRunner(Mutex<State>);

#[derive(Clone)]
pub(super) struct JobHandle(Arc<Mutex<Job>>);

pub(super) struct JobResult {
    pub running: bool,
    pub exit_code: Option<i32>,
    pub output: String,
    pub error: Option<String>,
    pub timed_out: bool,
}

pub(super) enum LaunchError {
    Busy(JobHandle),
    Closed,
    Spawn(JobHandle),
}

impl JobHandle {
    fn snapshot(&self, from: u64) -> Value {
        self.0.lock().unwrap().snapshot(from)
    }

    pub(super) fn tail(&self, limit: usize) -> JobResult {
        let job = self.0.lock().unwrap();
        let start = job.output.len().saturating_sub(limit);
        let units: Vec<_> = job.output.iter().skip(start).copied().collect();
        let running = *job.state.borrow() != JobPhase::Finished;
        JobResult {
            running,
            exit_code: job.exit_code,
            output: String::from_utf16_lossy(&units),
            error: job.error.clone(),
            timed_out: job.timed_out,
        }
    }

    pub(super) async fn wait(&self, limit: usize) -> JobResult {
        let mut phase = self.0.lock().unwrap().state.subscribe();
        let _ = phase.wait_for(|phase| *phase == JobPhase::Finished).await;
        self.tail(limit)
    }
}

impl JobRunner {
    pub(super) fn latest(&self) -> Option<JobHandle> {
        self.0.lock().unwrap().job.clone().map(JobHandle)
    }

    pub(super) fn launch(
        &self,
        title: &str,
        command: Command,
        cwd: &Path,
        home: &Path,
        timeout: Duration,
    ) -> Result<JobHandle, LaunchError> {
        let mut state = self.0.lock().unwrap();
        if state.closed {
            return Err(LaunchError::Closed);
        }
        if let Some(job) = &state.job {
            if *job.lock().unwrap().state.borrow() != JobPhase::Finished {
                return Err(LaunchError::Busy(JobHandle(Arc::clone(job))));
            }
        }
        state.seq = state.seq.saturating_add(1);
        let (status, phase) = watch::channel(JobPhase::Running);
        let mut job = Job {
            id: state.seq,
            command: title.to_owned(),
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
        let process = spawn_command(command, cwd, home);
        if let Err(error) = &process {
            job.finish(Err(io::Error::new(error.kind(), error.to_string())));
        }
        let job = Arc::new(Mutex::new(job));
        state.job = Some(Arc::clone(&job));
        match process {
            Ok((child, group)) => {
                tokio::spawn(run(child, group, phase, Arc::clone(&job), timeout));
                Ok(JobHandle(job))
            }
            Err(_) => Err(LaunchError::Spawn(JobHandle(job))),
        }
    }

    pub(super) async fn shutdown(&self) {
        let job = {
            let mut state = self.0.lock().unwrap();
            state.closed = true;
            state.job.clone()
        };
        if let Some(job) = job {
            job.lock().unwrap().stop();
            JobHandle(job).wait(0).await;
        }
    }
}

#[cfg(unix)]
type Group = libc::pid_t;

#[cfg(windows)]
type Group = std::os::windows::io::OwnedHandle;

fn shell(source: &str) -> Command {
    #[cfg(windows)]
    let command = {
        use std::os::windows::process::CommandExt;
        let mut command = Command::new("cmd.exe");
        command.args(["/d", "/s", "/c"]);
        command.as_std_mut().raw_arg(format!("\"{source}\""));
        command
    };
    #[cfg(unix)]
    let command = {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", source]);
        command
    };
    command
}

fn spawn_command(mut command: Command, cwd: &Path, home: &Path) -> io::Result<(Child, Group)> {
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED};
        command.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED);
    }
    if !home.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "host home is unavailable",
        ));
    }
    #[cfg(windows)]
    command.env("USERPROFILE", home);
    #[cfg(target_os = "macos")]
    {
        let git = multicc_core::git_binary::resolve_git_binary(Some(home))
            .filter(|path| path != Path::new("/usr/bin/git"))
            .unwrap_or_else(|| super::developer_tools::portable_git(home));
        if let Some(bin) = git.parent().filter(|_| is_executable(&git)) {
            let inherited = std::env::var_os("PATH").unwrap_or_default();
            let mut dirs: Vec<_> = std::env::split_paths(&inherited)
                .filter(|path| !path.as_os_str().is_empty() && path != bin)
                .collect();
            let index = dirs
                .iter()
                .position(|path| path == Path::new("/usr/bin"))
                .unwrap_or(0);
            dirs.insert(index, bin.to_path_buf());
            command.env(
                "PATH",
                std::env::join_paths(dirs).map_err(io::Error::other)?,
            );
        }
    }
    command
        .current_dir(cwd)
        .env("HOME", home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    let group = windows_job()?;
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
        let pid = child
            .id()
            .ok_or_else(|| io::Error::other("repair shell has no pid"))?;
        resume_shell(pid)?;
    }
    Ok((child, group))
}

impl Drop for JobRunner {
    fn drop(&mut self) {
        let state = self
            .0
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(job) = &state.job {
            job.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .stop();
        }
    }
}

async fn run(
    mut child: Child,
    group: Group,
    mut stop: watch::Receiver<JobPhase>,
    job: Arc<Mutex<Job>>,
    timeout: Duration,
) {
    let stdout = child.stdout.take().expect("repair output is piped");
    let stderr = child.stderr.take().expect("repair errors are piped");
    let mut out = tokio::spawn(collect(stdout, Arc::clone(&job)));
    let mut err = tokio::spawn(collect(stderr, Arc::clone(&job)));
    let (result, mut failure) = tokio::select! {
        status = child.wait() => {
            let cleanup = hard_stop(&group);
            (status, cleanup.err())
        }
        _ = async {
            let _ = stop.wait_for(|phase| *phase != JobPhase::Running).await;
        } => {
            stop_child(&mut child, &group).await
        }
        _ = tokio::time::sleep(timeout) => {
            job.lock().unwrap().timed_out = true;
            stop_child(&mut child, &group).await
        }
    };
    match tokio::time::timeout(Duration::from_secs(2), async {
        tokio::join!(&mut out, &mut err)
    })
    .await
    {
        Ok((stdout, stderr)) => {
            for stream in [stdout, stderr] {
                if let Err(error) = stream.map_err(io::Error::other).and_then(|value| value) {
                    failure.get_or_insert(error);
                }
            }
        }
        Err(_) => {
            out.abort();
            err.abort();
            failure.get_or_insert_with(|| {
                io::Error::new(io::ErrorKind::TimedOut, "repair shell output did not close")
            });
        }
    }
    let mut job = job.lock().unwrap();
    // Exit status and command output are facts from the child. A group
    // termination or pipe error is reported separately from those facts.
    if let Some(error) = failure {
        job.error = Some(error.to_string());
    }
    job.finish(result);
}

async fn stop_child(
    child: &mut Child,
    group: &Group,
) -> (io::Result<std::process::ExitStatus>, Option<io::Error>) {
    #[cfg(unix)]
    let graceful = match signal_group(*group, libc::SIGTERM) {
        Ok(true) => {
            tokio::time::sleep(Duration::from_millis(250)).await;
            None
        }
        Ok(false) => None,
        Err(error) => Some(error),
    };
    #[cfg(windows)]
    let graceful = None;
    let cleanup = hard_stop(group);
    if cleanup.is_err() {
        let _ = child.start_kill();
    }
    let status = match tokio::time::timeout(Duration::from_secs(3), child.wait()).await {
        Ok(status) => status,
        Err(error) => Err(error.into()),
    };
    (status, graceful.or_else(|| cleanup.err()))
}

#[cfg(unix)]
fn signal_group(group: Group, signal: libc::c_int) -> io::Result<bool> {
    if unsafe { libc::kill(-group, signal) } == 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ESRCH) {
        Ok(false)
    } else {
        Err(error)
    }
}

#[cfg(unix)]
fn hard_stop(group: &Group) -> io::Result<()> {
    signal_group(*group, libc::SIGKILL).map(|_| ())
}

#[cfg(windows)]
fn windows_job() -> io::Result<Group> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use windows_sys::Win32::System::JobObjects::{
        CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    let job = unsafe { Group::from_raw_handle(raw) };
    let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    if unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            std::mem::size_of_val(&limits) as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(job)
}

#[cfg(windows)]
fn resume_shell(pid: u32) -> io::Result<()> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::{ERROR_NO_MORE_FILES, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
    };
    use windows_sys::Win32::System::Threading::{
        GetProcessIdOfThread, OpenThread, ResumeThread, THREAD_QUERY_LIMITED_INFORMATION,
        THREAD_SUSPEND_RESUME,
    };

    // Command does not retain PROCESS_INFORMATION.hThread. Find the
    // suspended primary thread by its process ID after assigning the job.
    let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let snapshot = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of_val(&entry) as u32;
    let mut next = unsafe { Thread32First(snapshot.as_raw_handle(), &mut entry) };
    let mut thread_id = None;
    while next != 0 {
        if entry.th32OwnerProcessID == pid && thread_id.replace(entry.th32ThreadID).is_some() {
            return Err(io::Error::other(
                "repair shell has more than one initial thread",
            ));
        }
        entry.dwSize = std::mem::size_of_val(&entry) as u32;
        next = unsafe { Thread32Next(snapshot.as_raw_handle(), &mut entry) };
    }
    let end = io::Error::last_os_error();
    if end.raw_os_error() != Some(ERROR_NO_MORE_FILES as i32) {
        return Err(end);
    }
    let thread_id =
        thread_id.ok_or_else(|| io::Error::other("repair shell has no initial thread"))?;
    let raw = unsafe {
        OpenThread(
            THREAD_SUSPEND_RESUME | THREAD_QUERY_LIMITED_INFORMATION,
            0,
            thread_id,
        )
    };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    let thread = unsafe { OwnedHandle::from_raw_handle(raw) };
    if unsafe { GetProcessIdOfThread(thread.as_raw_handle()) } != pid {
        return Err(io::Error::other("repair shell thread identity changed"));
    }
    match unsafe { ResumeThread(thread.as_raw_handle()) } {
        1 => Ok(()),
        u32::MAX => Err(io::Error::last_os_error()),
        _ => Err(io::Error::other(
            "repair shell thread had an unexpected suspend count",
        )),
    }
}

#[cfg(windows)]
fn hard_stop(group: &Group) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::JobObjects::TerminateJobObject;

    if unsafe { TerminateJobObject(group.as_raw_handle(), 1) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

async fn collect(mut input: impl AsyncRead + Unpin, job: Arc<Mutex<Job>>) -> io::Result<()> {
    let mut bytes = [0; 8192];
    let mut pending = Vec::new();
    loop {
        let read = input.read(&mut bytes).await?;
        if read == 0 {
            break;
        }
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
    Ok(())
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
        &["winget", "choco", "scoop"][..]
    } else if cfg!(target_os = "macos") {
        &["brew"][..]
    } else {
        &[
            "git", "dnf", "yum", "apt-get", "apk", "pacman", "zypper", "brew",
        ][..]
    };
    let (located, toolchain) = tokio::join!(
        tokio::task::spawn_blocking(move || {
            names
                .iter()
                .map(|name| (*name, find_in_path(name)))
                .collect::<Vec<_>>()
        }),
        super::developer_tools::toolchain(home),
    );
    let (name, email) = if let Some(git) = &toolchain.git {
        tokio::join!(
            probe(git, &["config", "--get", "user.name"], home),
            probe(git, &["config", "--get", "user.email"], home),
        )
    } else {
        (None, None)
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

    let located = located.unwrap_or_default();
    let manager = located
        .iter()
        .find(|(_, path)| path.is_some())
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
    json!({
        "ok":true,"platform":platform(),
        "git":{"available":toolchain.version.is_some(),"version":toolchain.version},
        "identity":{"name":name,"email":email,"valid":name.is_some() && email.is_some()},
        "account":account,"packageManager":manager,
        "suggestions":{"gitInstall":install,"gitInstallRunnable":install_runnable,
            "identity":(!fixes.is_empty()).then(|| fixes.join(" && "))},
    })
}

pub(super) fn platform() -> &'static str {
    if cfg!(windows) {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        std::env::consts::OS
    }
}

pub(super) fn find_in_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    #[cfg(windows)]
    let name = format!("{name}.exe");
    std::env::split_paths(&path)
        .map(|dir| {
            let candidate = dir.join(std::path::Path::new(&name));
            if candidate.is_absolute() {
                Ok(candidate)
            } else {
                std::env::current_dir().map(|cwd| cwd.join(candidate))
            }
        })
        .filter_map(Result::ok)
        .find(|path| is_executable(path))
}

pub(super) fn is_executable(path: &Path) -> bool {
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
}

pub(super) async fn probe(program: &Path, args: &[&str], cwd: &Path) -> Option<String> {
    let reply = probe_command(program, args, cwd, Duration::from_secs(3))
        .await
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

pub(super) async fn probe_command(
    program: &Path,
    args: &[&str],
    home: &Path,
    timeout: Duration,
) -> io::Result<std::process::Output> {
    let mut command = Command::new(program);
    #[cfg(windows)]
    command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    command
        .args(args)
        .current_dir(home)
        .env("HOME", home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = command.spawn()?;
    let stdout = child.stdout.take().expect("probe stdout is piped");
    let stderr = child.stderr.take().expect("probe stderr is piped");
    let (status, stdout, stderr) = tokio::time::timeout(timeout, async {
        tokio::try_join!(child.wait(), read_probe(stdout), read_probe(stderr))
    })
    .await??;
    Ok(std::process::Output {
        status,
        stdout,
        stderr,
    })
}

async fn read_probe(pipe: impl AsyncRead + Unpin) -> io::Result<Vec<u8>> {
    const LIMIT: u64 = 1024 * 1024;
    let mut bytes = Vec::new();
    pipe.take(LIMIT + 1).read_to_end(&mut bytes).await?;
    if bytes.len() as u64 > LIMIT {
        return Err(io::Error::other("host probe output limit exceeded"));
    }
    Ok(bytes)
}

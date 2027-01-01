//! Session-scoped PTY ownership for interactive and OAuth terminals.
//! Callers resolve and persist session metadata through the App's shared records.
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ffi::OsString;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tokio::sync::{broadcast, mpsc, oneshot, watch};

#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix as platform;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as platform;
mod tmux;

const BACKLOG_BYTES: usize = 512 * 1024;
const OUTPUT_FRAME: usize = 8192;
const OUTPUT_DRAIN: Duration = Duration::from_millis(500);
const TMUX_PROBE_CACHE_TTL: Duration = Duration::from_secs(2);
pub const TMUX_DETACH_MESSAGE: &str = "tmux client disconnected while its session is still running";

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub fn is_tmux_detach_exit(exit: &TerminalExit) -> bool {
    exit.error.as_deref() == Some(TMUX_DETACH_MESSAGE)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalBackend {
    Direct,
    Tmux,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TerminalSize {
    pub cols: u16,
    pub rows: u16,
}

impl Default for TerminalSize {
    fn default() -> Self {
        Self { cols: 80, rows: 24 }
    }
}

impl TerminalSize {
    fn validate(self) -> io::Result<()> {
        if (1..=i16::MAX as u16).contains(&self.cols) && (1..=i16::MAX as u16).contains(&self.rows)
        {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid terminal size",
            ))
        }
    }
}

#[derive(Clone, Debug)]
pub struct TerminalSpec {
    pub program: OsString,
    pub args: Vec<OsString>,
    pub cwd: Option<PathBuf>,
    /// Overrides and removals applied in order to the inherited environment.
    pub env: Vec<(OsString, Option<OsString>)>,
    pub size: TerminalSize,
    pub backend: TerminalBackend,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalExit {
    pub code: Option<i32>,
    pub signal: Option<i32>,
    pub requested: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TerminalStatus {
    Running { pid: u32 },
    Exited(TerminalExit),
}

pub struct TerminalOutput {
    pub backlog: Vec<u8>,
    pub receiver: broadcast::Receiver<Vec<u8>>,
}

struct Output {
    backlog: VecDeque<u8>,
    channel: Option<broadcast::Sender<Vec<u8>>>,
}

impl Output {
    fn new() -> Self {
        Self {
            backlog: VecDeque::new(),
            channel: Some(broadcast::channel(64).0),
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        let trim = (self.backlog.len() + bytes.len()).saturating_sub(BACKLOG_BYTES);
        self.backlog.drain(..trim);
        self.backlog.extend(bytes);
        if let Some(channel) = &self.channel {
            let _ = channel.send(bytes.to_vec());
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stop {
    Running,
    Shutdown,
    Explicit,
}

enum Control {
    Write(Vec<u8>, oneshot::Sender<io::Result<()>>),
    Resize(TerminalSize, oneshot::Sender<io::Result<()>>),
}

#[derive(Clone)]
pub struct TerminalHandle {
    status: watch::Receiver<TerminalStatus>,
    stop: watch::Sender<Stop>,
    control: mpsc::Sender<Control>,
    output: Arc<Mutex<Output>>,
    last_activity_ms: Arc<AtomicU64>,
    target: Option<tmux::Target>,
}

fn closed() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "terminal has exited")
}

impl TerminalHandle {
    /// Backlog and live frames are read under the same lock. A lagged receiver
    /// can subscribe again to recover the currently retained terminal output.
    pub fn subscribe(&self) -> TerminalOutput {
        let output = self.output.lock().unwrap();
        TerminalOutput {
            backlog: output.backlog.iter().copied().collect(),
            receiver: match &output.channel {
                Some(sender) => sender.subscribe(),
                None => broadcast::channel(1).1,
            },
        }
    }

    pub fn status(&self) -> TerminalStatus {
        self.status.borrow().clone()
    }

    pub fn last_activity_ms(&self) -> u64 {
        self.last_activity_ms.load(Ordering::Relaxed)
    }

    pub async fn wait(&self) -> TerminalExit {
        let mut status = self.status.clone();
        loop {
            if let TerminalStatus::Exited(exit) = &*status.borrow_and_update() {
                return exit.clone();
            }
            if status.changed().await.is_err() {
                return TerminalExit {
                    code: None,
                    signal: None,
                    requested: *self.stop.borrow() != Stop::Running,
                    error: Some("terminal supervisor exited without a status".into()),
                };
            }
        }
    }

    pub async fn write(&self, bytes: &[u8]) -> io::Result<()> {
        self.control(|reply| Control::Write(bytes.to_vec(), reply))
            .await
    }

    pub async fn resize(&self, size: TerminalSize) -> io::Result<()> {
        size.validate()?;
        self.control(|reply| Control::Resize(size, reply)).await
    }

    async fn control(
        &self,
        command: impl FnOnce(oneshot::Sender<io::Result<()>>) -> Control,
    ) -> io::Result<()> {
        let (send, receive) = oneshot::channel();
        self.control
            .send(command(send))
            .await
            .map_err(|_| closed())?;
        receive.await.map_err(|_| closed())?
    }

    fn request_stop(&self, mode: Stop) {
        self.stop.send_if_modified(|current| {
            if *current == Stop::Running || (*current == Stop::Shutdown && mode == Stop::Explicit) {
                *current = mode;
                true
            } else {
                false
            }
        });
    }
}

#[derive(Default)]
struct ManagerState {
    closed: bool,
    sessions: HashMap<String, TerminalHandle>,
    launches: VecDeque<String>,
    tmux_probe_cache: Option<(Instant, BTreeMap<String, Option<u64>>)>,
}

#[derive(Clone, Default)]
pub struct TerminalManager {
    // The async mutex orders process creation with shutdown. The short-lived
    // state mutex allows status/get to remain synchronous for WS handlers.
    launch: Arc<tokio::sync::Mutex<()>>,
    state: Arc<Mutex<ManagerState>>,
}

impl TerminalManager {
    pub async fn start(&self, session_id: &str, spec: TerminalSpec) -> io::Result<TerminalHandle> {
        validate(session_id, &spec)?;
        let manager = self.clone();
        let id = session_id.to_owned();
        // Once admitted, launch and registration finish even if the caller disconnects.
        tokio::spawn(async move { manager.start_owned(id, spec).await })
            .await
            .map_err(io::Error::other)?
    }

    async fn start_owned(&self, id: String, spec: TerminalSpec) -> io::Result<TerminalHandle> {
        let _launch = self.launch.lock().await;
        {
            let state = self.state.lock().unwrap();
            if state.closed {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "terminal manager is shutting down",
                ));
            }
            if state
                .sessions
                .get(&id)
                .is_some_and(|handle| matches!(handle.status(), TerminalStatus::Running { .. }))
            {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "terminal session already running",
                ));
            }
        }

        let (spec, target) = match spec.backend {
            TerminalBackend::Direct => (spec, None),
            TerminalBackend::Tmux => {
                let (spec, target) = tmux::attach_spec(&id, spec).await?;
                (spec, Some(target))
            }
        };
        let process = match platform::spawn(spec).await {
            Ok(process) => process,
            Err(error) => {
                if let Some(target) = target.filter(|target| target.created) {
                    target.kill().await?;
                }
                return Err(error);
            }
        };
        let (status_tx, status) = watch::channel(TerminalStatus::Running { pid: process.pid });
        let (stop, stop_rx) = watch::channel(Stop::Running);
        let (control, control_rx) = mpsc::channel(16);
        let output = Arc::new(Mutex::new(Output::new()));
        let last_activity_ms = Arc::new(AtomicU64::new(now_ms()));
        let handle = TerminalHandle {
            status,
            stop,
            control,
            output: Arc::clone(&output),
            last_activity_ms: Arc::clone(&last_activity_ms),
            target: target.clone(),
        };
        {
            let mut state = self.state.lock().unwrap();
            state.sessions.insert(id.clone(), handle.clone());
            state.launches.retain(|previous| previous != &id);
            state.launches.push_back(id);
            state.tmux_probe_cache = None;
            // Retain the last 128 completed sessions for late exit listeners.
            let completed = state
                .launches
                .iter()
                .filter(|id| matches!(state.sessions[*id].status(), TerminalStatus::Exited(_)))
                .count();
            if completed > 128 {
                if let Some(index) = state
                    .launches
                    .iter()
                    .position(|id| matches!(state.sessions[id].status(), TerminalStatus::Exited(_)))
                {
                    if let Some(expired) = state.launches.remove(index) {
                        state.sessions.remove(&expired);
                    }
                }
            }
        }

        tokio::spawn(supervise(
            process,
            target,
            stop_rx,
            control_rx,
            output,
            last_activity_ms,
            status_tx,
        ));
        Ok(handle)
    }

    pub async fn has_tmux_session(&self, session_id: &str) -> bool {
        if session_id.is_empty()
            || session_id.len() > 200
            || !session_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            return false;
        }
        tmux::session_exists(session_id).await
    }

    pub async fn attach_tmux(
        &self,
        session_id: &str,
        size: TerminalSize,
    ) -> io::Result<TerminalHandle> {
        size.validate()?;
        if session_id.is_empty()
            || session_id.len() > 200
            || !session_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid terminal session id",
            ));
        }
        let manager = self.clone();
        let id = session_id.to_owned();
        tokio::spawn(async move { manager.attach_tmux_owned(id, size).await })
            .await
            .map_err(io::Error::other)?
    }

    async fn attach_tmux_owned(
        &self,
        id: String,
        size: TerminalSize,
    ) -> io::Result<TerminalHandle> {
        let _launch = self.launch.lock().await;
        {
            let state = self.state.lock().unwrap();
            if state.closed {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "terminal manager is shutting down",
                ));
            }
            if let Some(handle) = state
                .sessions
                .get(&id)
                .filter(|handle| matches!(handle.status(), TerminalStatus::Running { .. }))
            {
                return Ok(handle.clone());
            }
        }
        let (spec, target) = tmux::attach_existing(&id, size).await?;
        let process = platform::spawn(spec).await?;
        let (status_tx, status) = watch::channel(TerminalStatus::Running { pid: process.pid });
        let (stop, stop_rx) = watch::channel(Stop::Running);
        let (control, control_rx) = mpsc::channel(16);
        let output = Arc::new(Mutex::new(Output::new()));
        let last_activity_ms = Arc::new(AtomicU64::new(now_ms()));
        let handle = TerminalHandle {
            status,
            stop,
            control,
            output: Arc::clone(&output),
            last_activity_ms: Arc::clone(&last_activity_ms),
            target: Some(target.clone()),
        };
        {
            let mut state = self.state.lock().unwrap();
            state.sessions.insert(id.clone(), handle.clone());
            state.launches.retain(|previous| previous != &id);
            state.launches.push_back(id);
            state.tmux_probe_cache = None;
        }
        tokio::spawn(supervise(
            process,
            Some(target),
            stop_rx,
            control_rx,
            output,
            last_activity_ms,
            status_tx,
        ));
        Ok(handle)
    }

    pub fn get(&self, session_id: &str) -> Option<TerminalHandle> {
        self.state.lock().unwrap().sessions.get(session_id).cloned()
    }

    pub fn status(&self, session_id: &str) -> Option<TerminalStatus> {
        self.get(session_id).map(|handle| handle.status())
    }

    /// Return currently live terminal sessions mapped to their last activity timestamp (ms).
    /// When `include_detached_tmux` is true, also includes surviving detached `multicc-*` tmux
    /// sessions (via a short TTL cache so high-frequency snapshot polls avoid spawning `tmux`).
    pub fn live_sessions_sync(&self, include_detached_tmux: bool) -> BTreeMap<String, Option<u64>> {
        let mut live = BTreeMap::new();
        let cached_tmux = {
            let state = self.state.lock().unwrap();
            for (id, handle) in &state.sessions {
                if matches!(handle.status(), TerminalStatus::Running { .. }) {
                    live.insert(id.clone(), Some(handle.last_activity_ms()));
                }
            }
            if include_detached_tmux {
                state
                    .tmux_probe_cache
                    .as_ref()
                    .filter(|(at, _)| at.elapsed() < TMUX_PROBE_CACHE_TTL)
                    .map(|(_, sessions)| sessions.clone())
            } else {
                None
            }
        };
        if include_detached_tmux {
            let tmux_sessions = match cached_tmux {
                Some(cached) => cached,
                None => {
                    let probed = tmux::list_live_sessions_sync();
                    let mut state = self.state.lock().unwrap();
                    state.tmux_probe_cache = Some((Instant::now(), probed.clone()));
                    probed
                }
            };
            for (id, activity_ms) in tmux_sessions {
                live.entry(id).or_insert(activity_ms);
            }
        }
        live
    }

    pub async fn stop(&self, session_id: &str) -> io::Result<Option<TerminalExit>> {
        let _launch = self.launch.lock().await;
        self.state.lock().unwrap().tmux_probe_cache = None;
        let Some(handle) = self.get(session_id) else {
            return Ok(None);
        };
        if let TerminalStatus::Exited(exit) = handle.status() {
            if let Some(target) = &handle.target {
                target.kill().await?;
            }
            return Ok(Some(exit));
        }
        handle.request_stop(Stop::Explicit);
        drop(_launch);
        Ok(Some(handle.wait().await))
    }

    /// Direct terminals terminate. Detached tmux sessions remain recoverable
    /// across a gateway restart; explicit stop destroys their tmux session.
    pub async fn shutdown(&self) -> io::Result<()> {
        let _launch = self.launch.lock().await;
        let running: Vec<_> = {
            let mut state = self.state.lock().unwrap();
            state.closed = true;
            state.tmux_probe_cache = None;
            state
                .sessions
                .values()
                .filter(|handle| matches!(handle.status(), TerminalStatus::Running { .. }))
                .cloned()
                .collect()
        };
        for handle in &running {
            handle.request_stop(Stop::Shutdown);
        }
        let mut first_error = None;
        for handle in running {
            if let Some(error) = handle.wait().await.error {
                first_error.get_or_insert(error);
            }
        }
        first_error.map_or(Ok(()), |error| Err(io::Error::other(error)))
    }
}

fn validate(session_id: &str, spec: &TerminalSpec) -> io::Result<()> {
    if session_id.is_empty()
        || session_id.len() > 200
        || !session_id.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(byte, b'-' | b'_')
                || (byte == b'.' && spec.backend == TerminalBackend::Direct)
        })
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid terminal session id",
        ));
    }
    if spec.program.is_empty()
        || spec.env.iter().any(|(key, _)| {
            key.is_empty()
                || key.as_encoded_bytes().contains(&b'=')
                || key.as_encoded_bytes().contains(&0)
        })
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid terminal command or environment",
        ));
    }
    spec.size.validate()
}

async fn supervise(
    process: platform::Process,
    target: Option<tmux::Target>,
    mut stop: watch::Receiver<Stop>,
    mut controls: mpsc::Receiver<Control>,
    output: Arc<Mutex<Output>>,
    last_activity_ms: Arc<AtomicU64>,
    status: watch::Sender<TerminalStatus>,
) {
    let platform::Process {
        mut child,
        mut reader,
        writer,
        ..
    } = process;
    let stream = Arc::clone(&output);
    let read_activity = Arc::clone(&last_activity_ms);
    let mut reader_task = tokio::spawn(async move {
        let mut bytes = [0; OUTPUT_FRAME];
        loop {
            let count = reader.read(&mut bytes).await?;
            if count == 0 {
                return Ok::<_, io::Error>(());
            }
            read_activity.store(now_ms(), Ordering::Relaxed);
            stream.lock().unwrap().push(&bytes[..count]);
        }
    });
    let resize_target = target.clone();
    let write_activity = Arc::clone(&last_activity_ms);
    let writer_task = tokio::spawn(async move {
        while let Some(control) = controls.recv().await {
            match control {
                Control::Write(bytes, reply) => {
                    write_activity.store(now_ms(), Ordering::Relaxed);
                    let _ = reply.send(writer.write(&bytes).await);
                }
                Control::Resize(size, reply) => {
                    let result = match writer.resize(size).await {
                        Ok(()) => match &resize_target {
                            Some(target) => target.resize(size).await,
                            None => Ok(()),
                        },
                        Err(error) => Err(error),
                    };
                    let _ = reply.send(result);
                }
            }
        }
    });

    let mut exit = TerminalExit {
        code: None,
        signal: None,
        requested: false,
        error: None,
    };
    let mut mode = Stop::Running;
    let mut reader_done = false;
    let mut pane_status = None;
    let mut tick = tokio::time::interval(Duration::from_millis(35));
    let mut tmux_watch = Box::pin(async {
        match &target {
            Some(target) => target.wait_for_pane().await,
            None => std::future::pending().await,
        }
    });
    let mut reaped = false;
    loop {
        tokio::select! {
            biased;
            requested = async {
                let _ = stop.wait_for(|mode| *mode != Stop::Running).await;
                *stop.borrow()
            } => {
                mode = requested;
                exit.requested = mode != Stop::Running;
                break;
            }
            result = &mut reader_task, if !reader_done => {
                reader_done = true;
                match result {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => {
                        exit.error = Some(error.to_string());
                        break;
                    }
                    Err(error) => {
                        exit.error = Some(error.to_string());
                        break;
                    }
                }
            }
            pane = &mut tmux_watch => {
                pane_status = Some(pane);
                break;
            }
            _ = tick.tick() => match child.try_wait() {
                Ok(Some((code, signal))) => {
                    reaped = true;
                    exit.code = code;
                    exit.signal = signal;
                    break;
                }
                Ok(None) => {}
                Err(error) => {
                    exit.error = Some(error.to_string());
                    break;
                }
            }
        }
    }
    drop(tmux_watch);
    let preserve_pane =
        mode == Stop::Shutdown || (mode == Stop::Running && !matches!(&pane_status, Some(Ok(_))));
    if let Some(target) = &target {
        if let Some(pane) = pane_status {
            match pane {
                Ok(pane) => {
                    exit.code = pane.code;
                    exit.signal = pane.signal;
                }
                Err(error) => {
                    exit.error.get_or_insert_with(|| error.to_string());
                }
            }
        } else if preserve_pane && mode == Stop::Running {
            match target.pane_status().await {
                Ok(Some(pane)) => {
                    exit.code = pane.code;
                    exit.signal = pane.signal;
                    if let Err(error) = target.kill().await {
                        exit.error.get_or_insert_with(|| error.to_string());
                    }
                }
                Ok(None) => {
                    if exit.error.is_none() {
                        exit.error = Some(
                            "tmux client disconnected while its session is still running".into(),
                        );
                    }
                }
                Err(error) => {
                    exit.error.get_or_insert_with(|| error.to_string());
                }
            }
        }
        if !preserve_pane {
            if let Err(error) = target.kill().await {
                exit.error.get_or_insert_with(|| error.to_string());
            }
        }
    }
    if let Err(error) = child.terminate(reaped).await {
        exit.error.get_or_insert_with(|| error.to_string());
    }
    if !reaped {
        match child.reap().await {
            Ok((code, signal)) if exit.code.is_none() && exit.signal.is_none() => {
                exit.code = code;
                exit.signal = signal;
            }
            Ok(_) => {}
            Err(error) => {
                exit.error.get_or_insert_with(|| error.to_string());
            }
        }
    }
    drop(child);
    writer_task.abort();
    let _ = writer_task.await;
    if !reader_done
        && tokio::time::timeout(OUTPUT_DRAIN, &mut reader_task)
            .await
            .is_err()
    {
        reader_task.abort();
        let _ = reader_task.await;
    }
    output.lock().unwrap().channel.take();
    status.send_replace(TerminalStatus::Exited(exit));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_size_is_standard_80x24() {
        let size = TerminalSize::default();
        assert_eq!(size.cols, 80);
        assert_eq!(size.rows, 24);
    }

    #[test]
    fn recognizes_tmux_detach_exit_sentinel() {
        let detached = TerminalExit {
            code: None,
            signal: None,
            error: Some(TMUX_DETACH_MESSAGE.to_string()),
            requested: false,
        };
        assert!(is_tmux_detach_exit(&detached));
        let normal = TerminalExit {
            code: Some(0),
            signal: None,
            error: None,
            requested: false,
        };
        assert!(!is_tmux_detach_exit(&normal));
    }

    #[test]
    fn manager_starts_empty_and_reports_absent_session() {
        let manager = TerminalManager::default();
        assert!(manager.get("missing-session").is_none());
        assert!(manager.status("missing-session").is_none());
    }
}

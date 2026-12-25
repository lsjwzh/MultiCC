//! 无宿主绑定的 Claude 常驻进程与控制通道。
//! 网关和 Node 适配层可以订阅相同的进程事件。协议校验、初始化、
//! 中断、管道排空及退出顺序均由此所有者统一处理。
use crate::{
    claude_lane::{
        self, Classified, CliCompatStatus, ControlResponse, LaneState, LaunchInput, LineFramer,
        PeerProtocol, PendingKind,
    },
    js::buffer::Utf8Decoder,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fmt;
#[cfg(unix)]
use std::os::unix::process::ExitStatusExt;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::{mpsc, oneshot, Notify};

/// How long the host may take to record a freshly spawned lane before the CLI
/// is declared unusable. The callback performs the orchestration-owner writer
/// transition; without this bound a wedged owner pipe left a spawned CLI that
/// never received `initialize` (and therefore never the prompt) while the turn
/// stayed `in_flight`. 30s mirrors the initialize handshake budget below and is
/// far below the 10-minute native turn idle deadline.
const START_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);

/// The real CLI is given 30s to answer `initialize` (the existing default).
const DEFAULT_INITIALIZE_TIMEOUT_MS: u64 = 30_000;

#[derive(Debug)]
pub struct LaneError(String);

impl fmt::Display for LaneError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for LaneError {}

type Result<T> = std::result::Result<T, LaneError>;

#[derive(Debug)]
pub enum Event {
    Message(String),
    Error(String),
    HookCallback {
        request_id: String,
        input: Value,
    },
    ControlCancel {
        request_id: String,
    },
    Exit {
        code: Option<i32>,
        signal: Option<String>,
        stderr_tail: String,
    },
}

#[derive(Debug)]
pub(crate) enum ChannelEvent {
    Message {
        raw: String,
        parsed: Value,
    },
    Error(String),
    HookCallback {
        request_id: String,
        input: Value,
    },
    ControlCancel {
        request_id: String,
    },
    Exit {
        code: Option<i32>,
        signal: Option<String>,
        stderr_tail: String,
    },
}

impl ChannelEvent {
    fn into_event(self) -> Event {
        match self {
            ChannelEvent::Message { raw, .. } => Event::Message(raw),
            ChannelEvent::Error(err) => Event::Error(err),
            ChannelEvent::HookCallback { request_id, input } => {
                Event::HookCallback { request_id, input }
            }
            ChannelEvent::ControlCancel { request_id } => Event::ControlCancel { request_id },
            ChannelEvent::Exit {
                code,
                signal,
                stderr_tail,
            } => Event::Exit {
                code,
                signal,
                stderr_tail,
            },
        }
    }
}

enum EventSink {
    Callback(Box<dyn Fn(Event) + Send + Sync>),
    Channel(mpsc::Sender<ChannelEvent>),
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct StartInput {
    pub binary: String,
    pub binary_args: Vec<String>,
    #[serde(flatten)]
    pub launch: LaunchInput,
    pub cwd: Option<String>,
    pub hook_callback: bool,
    pub initialize_timeout_ms: Option<f64>,
    pub control_timeout_ms: Option<f64>,
    #[serde(skip)]
    pub writer: Option<crate::writer_group::ChatWriter>,
}

fn error(message: impl Into<String>) -> LaneError {
    LaneError(message.into())
}

enum WriteCmd {
    Line(String),
    End,
}

#[derive(Clone)]
enum InitState {
    Waiting,
    Ready,
    Failed(String),
}

struct Inner {
    sink: EventSink,
    state: Mutex<LaneState>,
    pending: Mutex<HashMap<String, (PendingKind, oneshot::Sender<ControlResponse>)>>,
    writer: Mutex<Option<mpsc::UnboundedSender<WriteCmd>>>,
    kill: Mutex<Option<mpsc::UnboundedSender<Option<String>>>>,
    init: Mutex<InitState>,
    init_notify: Notify,
    stderr: Arc<Mutex<String>>,
    alive: AtomicBool,
    protocol_failed: AtomicBool,
    protocol_failed_notify: Notify,
    pid: AtomicI32,
    control_timeout_ms: AtomicU64,
}

impl Inner {
    async fn emit_async(&self, event: ChannelEvent) {
        match &self.sink {
            EventSink::Callback(callback) => (callback)(event.into_event()),
            EventSink::Channel(sender) => {
                if self.protocol_failed.load(Ordering::SeqCst) {
                    return;
                }
                let failed = self.protocol_failed_notify.notified();
                tokio::pin!(failed);
                // Re-check after registering the waiter so a concurrent
                // fail_protocol notification cannot be missed.
                if self.protocol_failed.load(Ordering::SeqCst) {
                    return;
                }
                tokio::select! {
                    biased;
                    _ = &mut failed => {}
                    _ = sender.send(event) => {}
                }
            }
        }
    }

    fn emit_terminal_sync(&self, event: ChannelEvent) {
        match &self.sink {
            EventSink::Callback(callback) => (callback)(event.into_event()),
            EventSink::Channel(sender) => {
                if let Err(mpsc::error::TrySendError::Full(event)) = sender.try_send(event) {
                    let sender = sender.clone();
                    tokio::spawn(async move {
                        let _ = sender.send(event).await;
                    });
                }
            }
        }
    }

    async fn emit_terminal_async(&self, event: ChannelEvent) {
        match &self.sink {
            EventSink::Callback(callback) => (callback)(event.into_event()),
            EventSink::Channel(sender) => {
                let _ = sender.send(event).await;
            }
        }
    }

    // 协议失效只有一个终态；后续缓冲帧不得再成为成功结果。
    fn fail_protocol(&self, reason: &str) {
        if self.protocol_failed.swap(true, Ordering::SeqCst) {
            return;
        }
        self.protocol_failed_notify.notify_waiters();
        self.fail_pending(reason);
        self.fail_init(reason);
        self.emit_terminal_sync(ChannelEvent::Error(reason.to_string()));
        if let Some(sender) = self.kill.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            let _ = sender.send(Some("SIGKILL".into()));
        }
    }
    fn write(&self, line: String) -> Result<()> {
        if self.protocol_failed.load(Ordering::SeqCst) {
            return Err(error("Claude lane protocol failed"));
        }
        let sender = self
            .writer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| error("Claude lane is not running"))?;
        sender
            .send(WriteCmd::Line(line))
            .map_err(|_| error("Claude lane stdin is closed"))
    }

    /// A skipped non-JSON stdout line goes into the diagnostic tail, so a CLI
    /// that dies right after it still leaves a readable failure.
    fn note_non_json(&self, line: &str) {
        let text: String = line.chars().take(500).collect();
        let mut tail = self.stderr.lock().unwrap_or_else(|e| e.into_inner());
        tail.push_str("\n[non-JSON stdout] ");
        tail.push_str(&text);
        let count = tail.chars().count();
        if count > 4000 {
            *tail = tail.chars().skip(count - 4000).collect();
        }
    }

    fn fail_pending(&self, reason: &str) {
        let pending = {
            let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *pending)
        };
        for (id, (kind, sender)) in pending {
            let _ = sender.send(ControlResponse {
                request_id: id,
                success: false,
                payload: json!({}),
                error: Some(reason.to_string()),
                error_code: Some("lane_closed".into()),
            });
            let _ = kind;
        }
    }

    fn fail_init(&self, reason: &str) {
        let mut init = self.init.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(*init, InitState::Waiting) {
            *init = InitState::Failed(reason.to_string());
            drop(init);
            self.init_notify.notify_waiters();
        }
    }

    fn mark_initialized(&self) {
        let mut init = self.init.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(*init, InitState::Waiting) {
            *init = InitState::Ready;
            drop(init);
            self.init_notify.notify_waiters();
        }
    }

    async fn wait_initialized(&self) -> Result<()> {
        loop {
            let notified = self.init_notify.notified();
            {
                let init = self.init.lock().unwrap_or_else(|e| e.into_inner());
                match &*init {
                    InitState::Ready => return Ok(()),
                    InitState::Failed(reason) => return Err(error(reason.clone())),
                    InitState::Waiting => {}
                }
            }
            notified.await;
        }
    }

    async fn control(&self, kind: PendingKind, line: String, timeout: Duration) -> Result<String> {
        // The caller already built the line with a fresh id; recover it so the
        // pending entry is keyed exactly like the response.
        let request_id = serde_json::from_str::<serde_json::Value>(&line)
            .ok()
            .and_then(|value| {
                value
                    .get("request_id")
                    .and_then(|id| id.as_str())
                    .map(str::to_string)
            })
            .ok_or_else(|| error("control request is missing request_id"))?;
        let (sender, receiver) = oneshot::channel();
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(request_id.clone(), (kind, sender));
        if let Err(write_error) = self.write(line) {
            self.pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&request_id);
            return Err(write_error);
        }
        match tokio::time::timeout(timeout, receiver).await {
            Ok(Ok(response)) => {
                if response.success {
                    Ok(response.payload.to_string())
                } else {
                    Err(error(response.error.unwrap_or_else(|| {
                        "Claude Code rejected the control request".to_string()
                    })))
                }
            }
            Ok(Err(_)) => Err(error("Claude lane control channel closed")),
            Err(_) => {
                self.pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&request_id);
                Err(error("Claude Code control request timed out"))
            }
        }
    }

    fn control_timeout(&self) -> Duration {
        Duration::from_millis(self.control_timeout_ms.load(Ordering::SeqCst))
    }

    fn next_id(&self) -> String {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .request_id()
    }

    async fn handle_line(self: &Arc<Self>, line: &str) {
        if self.protocol_failed.load(Ordering::SeqCst) {
            return;
        }
        let (classified, parsed) = match claude_lane::classify_line_parsed(line) {
            Ok(classified) => classified,
            Err(_) => {
                // The SDK's transport logs and skips a non-JSON stdout line
                // (`Non-JSON stdout: …`); only the process exit ends the stream.
                self.note_non_json(line);
                return;
            }
        };
        match classified {
            Classified::Blank | Classified::KeepAlive { .. } | Classified::Swallowed => {}
            Classified::ControlResponse(response) => {
                let initialize = {
                    let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    state.initialize_request.as_deref() == Some(response.request_id.as_str())
                };
                if initialize {
                    if response.success {
                        let peer = {
                            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                            state.mark_initialized_with(&response.payload);
                            state.peer.clone()
                        };
                        if peer.compat_status() == CliCompatStatus::TooOld {
                            eprintln!(
                                "[multicc-claude-process] Claude Code {} is older than MIN_SUPPORTED_CLI_VERSION ({}); running in degraded compatibility mode",
                                peer.cli_version.as_deref().unwrap_or("unknown"),
                                claude_lane::MIN_SUPPORTED_CLI_VERSION,
                            );
                        }
                        self.mark_initialized();
                    } else {
                        let message = response
                            .error
                            .clone()
                            .unwrap_or_else(|| "Claude Code rejected initialize".to_string());
                        self.fail_protocol(&message);
                    }
                }
                let sender = self
                    .pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&response.request_id);
                if let Some((_, sender)) = sender {
                    let _ = sender.send(response);
                }
            }
            Classified::HookCallback(hook) => {
                self.emit_async(ChannelEvent::HookCallback {
                    request_id: hook.request_id,
                    input: hook.input,
                })
                .await;
            }
            Classified::ControlCancel { request_id } => {
                self.emit_async(ChannelEvent::ControlCancel { request_id })
                    .await;
            }
            Classified::UnknownControlRequest {
                request_id,
                subtype,
            } => {
                // Answer exactly like the SDK without the matching callback:
                // the four `remote_*` requests stay unanswered because the
                // session tool service owns them, and older CLIs (< 2.1.332)
                // receive the pre-error_code envelope.
                let peer = self
                    .state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .peer
                    .clone();
                if let Some(line) =
                    claude_lane::control_request_answer_line_for(&peer, &request_id, &subtype)
                {
                    let _ = self.write(line);
                }
            }
            Classified::Stream(text) => {
                let parsed = parsed.unwrap_or(Value::Null);
                if parsed.get("type").and_then(Value::as_str) == Some("system")
                    && parsed.get("subtype").and_then(Value::as_str) == Some("init")
                {
                    self.state
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .peer
                        .merge_from_frame(&parsed);
                }
                self.emit_async(ChannelEvent::Message { raw: text, parsed })
                    .await;
            }
        }
    }
}

pub struct ClaudeProcess {
    inner: Arc<Inner>,
    started: AtomicBool,
}

impl ClaudeProcess {
    fn from_sink(sink: EventSink) -> Self {
        Self {
            inner: Arc::new(Inner {
                sink,
                state: Mutex::new(LaneState::new(claude_lane::random_prefix())),
                pending: Mutex::new(HashMap::new()),
                writer: Mutex::new(None),
                kill: Mutex::new(None),
                init: Mutex::new(InitState::Waiting),
                init_notify: Notify::new(),
                stderr: Arc::new(Mutex::new(String::new())),
                alive: AtomicBool::new(false),
                protocol_failed: AtomicBool::new(false),
                protocol_failed_notify: Notify::new(),
                pid: AtomicI32::new(0),
                control_timeout_ms: AtomicU64::new(10_000),
            }),
            started: AtomicBool::new(false),
        }
    }

    pub fn new(callback: impl Fn(Event) + Send + Sync + 'static) -> Self {
        Self::from_sink(EventSink::Callback(Box::new(callback)))
    }

    /// Backpressured channel-backed constructor for native Rust turn hosts.
    /// When the consumer falls behind, `reader_loop` awaits channel capacity
    /// instead of dropping frames or failing the turn.
    pub(crate) fn with_channel(capacity: usize) -> (Self, mpsc::Receiver<ChannelEvent>) {
        let (tx, rx) = mpsc::channel(capacity.max(1));
        (Self::from_sink(EventSink::Channel(tx)), rx)
    }

    pub fn pid(&self) -> i32 {
        self.inner.pid.load(Ordering::SeqCst)
    }

    pub fn alive(&self) -> bool {
        self.inner.alive.load(Ordering::SeqCst)
    }

    pub fn peer_protocol(&self) -> PeerProtocol {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .peer
            .clone()
    }

    pub fn stderr_tail(&self) -> String {
        self.inner
            .stderr
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Spawn the child, write the private settings file, send `initialize` and
    /// return `{ pid, argv }` (argv excludes the injected binary args).
    pub async fn start(&self, config: &str) -> Result<String> {
        self.claim_start()?;
        let input: StartInput = crate::json_lenient::from_str(config)
            .map_err(|parse| error(format!("invalid Claude lane config: {parse}")))?;
        self.spawn(
            input,
            |_| std::future::ready(Ok(())),
            START_HANDSHAKE_TIMEOUT,
        )
        .await
    }

    pub async fn start_native(&self, input: StartInput) -> Result<()> {
        self.start_native_bound(input, |_| std::future::ready(Ok(())))
            .await
    }

    pub async fn start_native_bound<F, Fut>(&self, input: StartInput, started: F) -> Result<()>
    where
        F: FnOnce(i32) -> Fut,
        Fut: std::future::Future<Output = std::result::Result<(), String>>,
    {
        self.start_native_bound_with_timeout(input, started, START_HANDSHAKE_TIMEOUT)
            .await
    }

    /// Same as [`Self::start_native_bound`] but with an explicit callback
    /// budget. Tests use a short budget instead of waiting the production 30s.
    async fn start_native_bound_with_timeout<F, Fut>(
        &self,
        input: StartInput,
        started: F,
        start_timeout: Duration,
    ) -> Result<()>
    where
        F: FnOnce(i32) -> Fut,
        Fut: std::future::Future<Output = std::result::Result<(), String>>,
    {
        self.claim_start()?;
        self.spawn(input, started, start_timeout).await.map(drop)
    }

    fn claim_start(&self) -> Result<()> {
        if self.started.swap(true, Ordering::SeqCst) {
            return Err(error("Claude lane already started"));
        }
        Ok(())
    }

    async fn spawn<F, Fut>(
        &self,
        input: StartInput,
        started: F,
        start_timeout: Duration,
    ) -> Result<String>
    where
        F: FnOnce(i32) -> Fut,
        Fut: std::future::Future<Output = std::result::Result<(), String>>,
    {
        if input.binary.trim().is_empty() {
            return Err(error("Claude binary is missing"));
        }
        let session_id = input.launch.session_id.clone();
        let launch = claude_lane::launch(&input.launch);
        if !input.launch.settings_path.is_empty() {
            let path = input.launch.settings_path.clone();
            let settings = launch.settings;
            tokio::task::spawn_blocking(move || write_private_settings(&path, &settings))
                .await
                .map_err(|join| error(format!("Claude settings worker failed: {join}")))??;
        }
        if let Some(ms) = input
            .control_timeout_ms
            .filter(|ms| ms.is_finite() && *ms > 0.0)
        {
            self.inner
                .control_timeout_ms
                .store(ms.min(600_000.0) as u64, Ordering::SeqCst);
        }
        let initialize_timeout = Duration::from_millis(
            input
                .initialize_timeout_ms
                .filter(|ms| ms.is_finite() && *ms > 0.0)
                .map(|ms| ms.min(600_000.0) as u64)
                .unwrap_or(DEFAULT_INITIALIZE_TIMEOUT_MS),
        );

        let mut command = tokio::process::Command::new(&input.binary);
        command
            .args(&input.binary_args)
            .args(&launch.argv)
            .env_clear()
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        for (key, value) in &launch.env {
            command.env(key, value);
        }
        if let Some(cwd) = input.cwd.as_deref().filter(|cwd| !cwd.is_empty()) {
            command.current_dir(cwd);
        }
        #[cfg(windows)]
        {
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        #[cfg(unix)]
        {
            // Group leader: the host holds this lane's writer lease until the
            // whole process group is gone, so background children the CLI
            // spawns itself stay registered under the same lease.
            command.process_group(0);
        }
        if let Some(writer) = &input.writer {
            writer.inherit(&mut command);
        }
        let mut child = command
            .spawn()
            .map_err(|spawn| error(format!("failed to spawn Claude Code: {spawn}")))?;
        let pid = child.id().unwrap_or(0) as i32;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        self.inner.pid.store(pid, Ordering::SeqCst);
        self.inner.alive.store(true, Ordering::SeqCst);

        let (write_tx, write_rx) = mpsc::unbounded_channel::<WriteCmd>();
        *self.inner.writer.lock().unwrap_or_else(|e| e.into_inner()) = Some(write_tx);
        let writer_task = stdin.map(|stdin| tokio::spawn(writer_loop(stdin, write_rx)));

        let (kill_tx, kill_rx) = mpsc::unbounded_channel::<Option<String>>();
        *self.inner.kill.lock().unwrap_or_else(|e| e.into_inner()) = Some(kill_tx);

        let stdout_task =
            stdout.map(|stdout| tokio::spawn(reader_loop(stdout, self.inner.clone())));
        let stderr_task =
            stderr.map(|stderr| tokio::spawn(stderr_loop(stderr, self.inner.stderr.clone())));
        tokio::spawn(supervise(
            child,
            kill_rx,
            self.inner.clone(),
            writer_task,
            stdout_task,
            stderr_task,
        ));
        // The host records the writer (and, on failover, transitions the
        // orchestration owner) before `initialize` is written. Bound that
        // callback so a stuck transition fails the start instead of leaving a
        // spawned CLI that never receives the prompt.
        let started_at = std::time::Instant::now();
        match tokio::time::timeout(start_timeout, started(pid)).await {
            Ok(Ok(())) => {}
            Ok(Err(message)) => return Err(error(message)),
            Err(_) => {
                eprintln!(
                    "[multicc-claude-process] start handshake timed out after {}ms (pid {pid}, session {session_id})",
                    started_at.elapsed().as_millis()
                );
                return Err(error(format!(
                    "claude_start_handshake_timeout: Claude lane did not record its writer within {}ms (pid {pid}); initialize was never sent",
                    start_timeout.as_millis()
                )));
            }
        }

        let request_id = {
            let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            state.begin_initialize()
        };
        let initialize = claude_lane::initialize_line(
            &request_id,
            input.hook_callback,
            input.launch.system_prompt_append.as_deref(),
        );
        self.inner.write(initialize)?;

        // Fail closed when the real CLI never answers initialize.
        let inner = self.inner.clone();
        let initialize_session = session_id;
        tokio::spawn(async move {
            if tokio::time::timeout(initialize_timeout, inner.wait_initialized())
                .await
                .is_err()
            {
                eprintln!(
                    "[multicc-claude-process] initialize handshake timed out after {}ms (pid {pid}, session {initialize_session})",
                    initialize_timeout.as_millis()
                );
                inner.fail_protocol("Claude Code did not answer initialize");
            }
        });

        Ok(json!({ "pid": pid, "argv": launch.argv }).to_string())
    }

    /// Write one already-built `user` line, waiting for the initialize
    /// handshake first (the conservative ordering; the JS SDK did not wait).
    pub async fn send_user(&self, line: String) -> Result<()> {
        self.inner.wait_initialized().await?;
        self.inner.write(line)
    }

    pub async fn interrupt(&self) -> Result<()> {
        let peer = self.peer_protocol();
        let id = self.inner.next_id();
        let line = claude_lane::interrupt_line_for(&peer, &id, true);
        self.inner
            .control(PendingKind::Interrupt, line, self.inner.control_timeout())
            .await?;
        Ok(())
    }

    pub async fn set_model(&self, model: Option<String>) -> Result<()> {
        let id = self.inner.next_id();
        let line = claude_lane::set_model_line(&id, model.as_deref());
        self.inner
            .control(PendingKind::SetModel, line, self.inner.control_timeout())
            .await?;
        Ok(())
    }

    /// MCP configuration can carry per-turn credentials; never print the
    /// request or response. Call only while the session is idle.
    pub async fn set_mcp_servers(&self, servers: Value) -> Result<()> {
        if !servers.is_object() {
            return Err(error("Claude MCP servers must be an object"));
        }
        let id = self.inner.next_id();
        let line = claude_lane::set_mcp_servers_line(&id, &servers);
        let response = self
            .inner
            .control(
                PendingKind::SetMcpServers,
                line,
                self.inner.control_timeout(),
            )
            .await?;
        let response: Value = serde_json::from_str(&response)
            .map_err(|_| error("invalid Claude MCP update response"))?;
        let errors = response
            .get("errors")
            .and_then(Value::as_object)
            .ok_or_else(|| error("invalid Claude MCP update response"))?;
        if !errors.is_empty() {
            return Err(error("Claude MCP server update failed"));
        }
        Ok(())
    }

    pub async fn get_task_output(&self, task_id: String) -> Result<String> {
        let peer = self.peer_protocol();
        if !peer.supports_get_task_output() {
            return Err(error(format!(
                "Claude Code {} does not support get_task_output (requires >= {})",
                peer.cli_version.as_deref().unwrap_or("unknown"),
                claude_lane::GET_TASK_OUTPUT_MIN_CLI_VERSION,
            )));
        }
        let id = self.inner.next_id();
        let line = claude_lane::get_task_output_line(&id, &task_id);
        self.inner
            .control(
                PendingKind::GetTaskOutput,
                line,
                self.inner.control_timeout(),
            )
            .await
    }

    pub async fn stop_task(&self, task_id: String) -> Result<()> {
        let id = self.inner.next_id();
        let line = claude_lane::stop_task_line(&id, &task_id);
        self.inner
            .control(PendingKind::StopTask, line, self.inner.control_timeout())
            .await?;
        Ok(())
    }

    pub fn respond_control(&self, request_id: String, response_json: String) -> Result<()> {
        let payload: serde_json::Value = crate::json_lenient::from_str(&response_json)
            .map_err(|parse| error(format!("invalid hook response: {parse}")))?;
        self.inner
            .write(claude_lane::control_response_line(&request_id, &payload))
    }

    pub fn respond_control_error(&self, request_id: String, message: String) -> Result<()> {
        self.inner.write(claude_lane::control_response_error_line(
            &request_id,
            &message,
            None,
        ))
    }

    pub fn close_input(&self) {
        if let Some(sender) = self
            .inner
            .writer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            let _ = sender.send(WriteCmd::End);
        }
    }

    pub fn kill(&self, signal: Option<String>) {
        if let Some(sender) = self
            .inner
            .kill
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            let _ = sender.send(Some(signal.unwrap_or_else(|| "SIGTERM".to_string())));
        }
    }
}

impl Drop for ClaudeProcess {
    fn drop(&mut self) {
        if let Some(sender) = self
            .inner
            .kill
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            let _ = sender.send(Some("SIGKILL".to_string()));
        }
    }
}

fn write_private_settings(path: &str, content: &str) -> Result<()> {
    use std::io::Write;
    if let Some(parent) = std::path::Path::new(path).parent() {
        std::fs::create_dir_all(parent)
            .map_err(|io| error(format!("cannot create Claude settings directory: {io}")))?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .map_err(|io| error(format!("cannot write Claude settings file: {io}")))?;
    file.write_all(content.as_bytes())
        .map_err(|io| error(format!("cannot write Claude settings file: {io}")))?;
    Ok(())
}

async fn writer_loop(mut stdin: ChildStdin, mut receiver: mpsc::UnboundedReceiver<WriteCmd>) {
    while let Some(command) = receiver.recv().await {
        match command {
            WriteCmd::Line(line) => {
                if stdin.write_all(line.as_bytes()).await.is_err() {
                    break;
                }
                if stdin.write_all(b"\n").await.is_err() || stdin.flush().await.is_err() {
                    break;
                }
            }
            WriteCmd::End => {
                let _ = stdin.shutdown().await;
                break;
            }
        }
    }
    // Dropping the pipe is the protocol's end-of-input.
    drop(stdin);
}

async fn reader_loop(mut stdout: ChildStdout, inner: Arc<Inner>) {
    let mut framer = LineFramer::new();
    let mut buffer = [0u8; 16 * 1024];
    loop {
        match stdout.read(&mut buffer).await {
            Ok(0) => break,
            Ok(read) => {
                for line in framer.push(&buffer[..read]) {
                    inner.handle_line(&line).await;
                    if inner.protocol_failed.load(Ordering::SeqCst) {
                        return;
                    }
                }
            }
            Err(_) => {
                inner.fail_protocol("Claude Code stdout read failed");
                return;
            }
        }
    }
    if let Some(tail) = framer.finish() {
        inner.handle_line(&tail).await;
    }
}

async fn stderr_loop(mut stderr: tokio::process::ChildStderr, tail: Arc<Mutex<String>>) {
    let mut buffer = [0u8; 8 * 1024];
    let mut decoder = Utf8Decoder::default();
    loop {
        match stderr.read(&mut buffer).await {
            Ok(0) => break,
            Ok(read) => {
                let text = decoder.feed(&buffer[..read]);
                let mut tail = tail.lock().unwrap_or_else(|e| e.into_inner());
                tail.push_str(&text);
                if tail.chars().count() > 4000 {
                    let keep: String = {
                        let count = tail.chars().count();
                        tail.chars().skip(count - 4000).collect()
                    };
                    *tail = keep;
                }
            }
            Err(_) => break,
        }
    }
    let suffix = decoder.finish();
    let mut tail = tail.lock().unwrap_or_else(|e| e.into_inner());
    tail.push_str(&suffix);
    let count = tail.chars().count();
    if count > 4000 {
        *tail = tail.chars().skip(count - 4000).collect();
    }
}

// 子进程退出不代表输出已读完。两条管道先排空，再发出唯一退出事件；
// 若派生进程一直持有管道，超时后取消读取并报告故障，不能遗留迟到回调。
async fn drain_pipe(task: Option<tokio::task::JoinHandle<()>>) -> bool {
    let Some(mut task) = task else {
        return true;
    };
    match tokio::time::timeout(Duration::from_millis(1000), &mut task).await {
        Ok(result) => result.is_ok(),
        Err(_) => {
            task.abort();
            let _ = task.await;
            false
        }
    }
}

async fn supervise(
    mut child: Child,
    mut kills: mpsc::UnboundedReceiver<Option<String>>,
    inner: Arc<Inner>,
    writer_task: Option<tokio::task::JoinHandle<()>>,
    stdout_task: Option<tokio::task::JoinHandle<()>>,
    stderr_task: Option<tokio::task::JoinHandle<()>>,
) {
    let status = loop {
        tokio::select! {
            waited = child.wait() => break waited.ok(),
            requested = kills.recv() => {
                if let Some(Some(signal)) = requested {
                    #[cfg(unix)]
                    signal_child(child.id(), &signal);
                    #[cfg(not(unix))]
                    { let _ = signal; let _ = child.start_kill(); }
                }
            }
        }
    };
    inner.alive.store(false, Ordering::SeqCst);
    inner
        .writer
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    inner.kill.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(task) = writer_task {
        task.abort();
        let _ = task.await;
    }
    let (stdout_drained, stderr_drained) =
        tokio::join!(drain_pipe(stdout_task), drain_pipe(stderr_task));
    if !stdout_drained || !stderr_drained {
        inner.fail_protocol("Claude Code output did not close after process exit");
    }
    let tail = inner
        .stderr
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let (code, signal) = match status {
        Some(status) => {
            #[cfg(unix)]
            let signal = status.signal().map(signal_name);
            #[cfg(not(unix))]
            let signal = None;
            (status.code(), signal)
        }
        None => (None, None),
    };
    inner.fail_pending("Claude Code process exited");
    inner.fail_init("Claude Code process exited");
    inner
        .emit_terminal_async(ChannelEvent::Exit {
            code,
            signal,
            stderr_tail: tail,
        })
        .await;
}

#[cfg(unix)]
fn signal_name(number: i32) -> String {
    match number {
        libc::SIGKILL => "SIGKILL".into(),
        libc::SIGINT => "SIGINT".into(),
        libc::SIGTERM => "SIGTERM".into(),
        other => other.to_string(),
    }
}

#[cfg(unix)]
fn signal_child(pid: Option<u32>, signal: &str) {
    let Some(pid) = pid else { return };
    let number = match signal {
        "SIGKILL" => libc::SIGKILL,
        "SIGINT" => libc::SIGINT,
        _ => libc::SIGTERM,
    };
    // SAFETY: sending a signal to a child pid we own.
    unsafe {
        libc::kill(pid as i32, number);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// The host `started` callback performs the orchestration-owner writer
    /// transition. If that owner pipe wedges, the CLI must not stay spawned
    /// forever waiting for `initialize`.
    #[tokio::test]
    async fn start_handshake_timeout_fails_when_started_callback_never_returns() {
        let lane = ClaudeProcess::new(|_| {});
        let input = StartInput {
            binary: "/bin/sh".into(),
            binary_args: vec!["-c".into(), "exec /bin/sleep 60".into()],
            ..Default::default()
        };
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            lane.start_native_bound_with_timeout(
                input,
                |_pid| std::future::pending::<std::result::Result<(), String>>(),
                Duration::from_millis(150),
            ),
        )
        .await
        .expect("the start handshake must be bounded");
        let error = result.expect_err("a hung started callback must fail the start");
        assert!(
            error.to_string().contains("did not record its writer"),
            "{error}"
        );
    }

    /// A CLI that consumes `initialize` but never answers must fail `send_user`
    /// rather than hang the caller forever.
    #[tokio::test]
    async fn initialize_timeout_fails_when_cli_never_answers() {
        let lane = ClaudeProcess::new(|_| {});
        let input = StartInput {
            binary: "/bin/sh".into(),
            binary_args: vec!["-c".into(), "while IFS= read -r line; do :; done".into()],
            initialize_timeout_ms: Some(150.0),
            ..Default::default()
        };
        lane.start_native_bound(input, |_| std::future::ready(Ok(())))
            .await
            .expect("lane must spawn");
        let error = tokio::time::timeout(
            Duration::from_secs(2),
            lane.send_user(r#"{"type":"user"}"#.into()),
        )
        .await
        .expect("send_user must not hang on an unanswered initialize")
        .expect_err("an unanswered initialize must fail send_user");
        assert!(error.to_string().contains("initialize"), "{error}");
    }

    /// Exercise the process owner directly. The fake CLI uses an absolute
    /// system shell and runs with an empty PATH.
    #[tokio::test]
    async fn supports_multiple_exchanges_and_interrupt_without_a_vm() {
        tokio::time::timeout(Duration::from_secs(10), async {
            let script = r#"
count=0
while IFS= read -r line; do
    case "$line" in
        *'"subtype":"initialize"'*|*'"subtype":"interrupt"'*)
            id=$(printf '%s\n' "$line" | /usr/bin/sed -n 's/.*"request_id":"\([^"]*\)".*/\1/p')
            printf '{"type":"control_response","response":{"subtype":"success","request_id":"%s"}}\n' "$id"
            ;;
        *'"type":"user"'*)
            count=$((count + 1))
            printf '{"type":"stream_event","event":{"number":%s}}\n' "$count"
            ;;
    esac
done
"#;
            let (events, mut receive) = mpsc::unbounded_channel();
            let lane = ClaudeProcess::new(move |event| {
                let _ = events.send(event);
            });
            lane.start(
                &json!({
                    "binary": "/bin/sh",
                    "binaryArgs": ["-c", script, "multicc-claude-fixture"],
                    "sessionId": "fixture",
                    "env": {"PATH": ""},
                })
                .to_string(),
            )
            .await
            .unwrap();
            assert!(lane.pid() > 0);
            lane.send_user(r#"{"type":"user","message":"first"}"#.into())
                .await
                .unwrap();
            assert!(matches!(
                receive.recv().await,
                Some(Event::Message(line)) if line == r#"{"type":"stream_event","event":{"number":1}}"#
            ));
            lane.interrupt().await.unwrap();
            lane.send_user(r#"{"type":"user","message":"second"}"#.into())
                .await
                .unwrap();
            assert!(matches!(
                receive.recv().await,
                Some(Event::Message(line)) if line == r#"{"type":"stream_event","event":{"number":2}}"#
            ));
            lane.close_input();
            assert!(matches!(
                receive.recv().await,
                Some(Event::Exit {
                    code: Some(0),
                    signal: None,
                    ..
                })
            ));
            assert!(!lane.alive());
        })
        .await
        .expect("shell fixture did not finish");
    }

    fn fixture_input(script: &str) -> String {
        json!({
            "binary": "/bin/sh",
            "binaryArgs": ["-c", script, "multicc-claude-fixture"],
            "sessionId": "fixture",
            "env": {"PATH": ""},
        })
        .to_string()
    }

    /// The SDK's transport skips a non-JSON stdout line instead of ending the
    /// stream. A stray banner, even a last one without a newline, must not
    /// fail an otherwise healthy lane; it stays readable in the tail.
    #[tokio::test]
    async fn non_json_stdout_lines_are_skipped_and_kept_in_the_diagnostic_tail() {
        tokio::time::timeout(Duration::from_secs(10), async {
            let script = r#"
while IFS= read -r line; do
    case "$line" in
        *'"subtype":"initialize"'*)
            id=$(printf '%s\n' "$line" | /usr/bin/sed -n 's/.*"request_id":"\([^"]*\)".*/\1/p')
            printf 'a banner that is not JSON\n'
            printf '{"type":"control_response","response":{"subtype":"success","request_id":"%s"}}\n' "$id"
            ;;
        *'"type":"user"'*)
            printf '{"type":"stream_event","event":{"number":7}}\n'
            printf 'trailing banner without newline'
            exit 3
            ;;
    esac
done
"#;
            let (events, mut receive) = mpsc::unbounded_channel();
            let lane = ClaudeProcess::new(move |event| {
                let _ = events.send(event);
            });
            lane.start(&fixture_input(script)).await.unwrap();
            lane.send_user(r#"{"type":"user","message":"first"}"#.into())
                .await
                .unwrap();
            assert!(matches!(
                receive.recv().await,
                Some(Event::Message(line)) if line == r#"{"type":"stream_event","event":{"number":7}}"#
            ));
            match receive.recv().await {
                Some(Event::Exit { code, .. }) => assert_eq!(code, Some(3)),
                other => panic!("a non-JSON line must not fail the lane: {other:?}"),
            }
            let tail = lane.stderr_tail();
            assert!(
                tail.contains("[non-JSON stdout] a banner that is not JSON"),
                "{tail}"
            );
            assert!(
                tail.contains("trailing banner without newline"),
                "{tail}"
            );
            assert!(!lane.alive());
        })
        .await
        .expect("shell fixture did not finish");
    }

    /// Without the matching callback the SDK declines `elicitation`, leaves the
    /// four `remote_*` requests to the session tool service, and answers the
    /// rest with `unsupported_request`.
    #[tokio::test]
    async fn control_requests_without_a_callback_are_answered_like_the_sdk() {
        tokio::time::timeout(Duration::from_secs(10), async {
            let script = r#"
while IFS= read -r line; do
    case "$line" in
        *'"subtype":"initialize"'*)
            id=$(printf '%s\n' "$line" | /usr/bin/sed -n 's/.*"request_id":"\([^"]*\)".*/\1/p')
            printf '{"type":"control_response","response":{"subtype":"success","request_id":"%s"}}\n' "$id"
            ;;
        *'"type":"user"'*)
            for id in elicitation remote_tool_call remote_control_work_secret mystery; do
                printf '{"type":"control_request","request_id":"%s","request":{"subtype":"%s"}}\n' "$id" "$id"
            done
            ;;
        *'"type":"control_response"'*)
            printf '{"type":"stream_event","event":{"echo":%s}}\n' "$line"
            ;;
    esac
done
"#;
            let (events, mut receive) = mpsc::unbounded_channel();
            let lane = ClaudeProcess::new(move |event| {
                let _ = events.send(event);
            });
            lane.start(&fixture_input(script)).await.unwrap();
            lane.send_user(r#"{"type":"user","message":"first"}"#.into())
                .await
                .unwrap();
            let mut answered = serde_json::Map::new();
            while answered.len() < 3 {
                let line = match tokio::time::timeout(Duration::from_secs(5), receive.recv()).await
                {
                    Ok(Some(Event::Message(line))) => line,
                    other => panic!("the lane must answer three requests: {other:?}"),
                };
                let echo = serde_json::from_str::<Value>(&line).unwrap()["event"]["echo"]
                    .clone();
                let id = echo["response"]["request_id"].as_str().unwrap_or_default();
                answered.insert(id.to_string(), echo["response"].clone());
            }
            let decline = &answered["elicitation"];
            assert_eq!(decline["subtype"], json!("success"));
            assert_eq!(decline["response"], json!({"action": "decline"}));
            for id in ["remote_control_work_secret", "mystery"] {
                let error = &answered[id];
                assert_eq!(error["subtype"], json!("error"), "{id}");
                assert_eq!(
                    error["error"],
                    json!(format!("Unsupported control request subtype: {id}"))
                );
                assert_eq!(error["error_code"], json!("unsupported_request"), "{id}");
            }
            assert!(!answered.contains_key("remote_tool_call"));
            lane.close_input();
            match receive.recv().await {
                Some(Event::Exit { code, .. }) => assert_eq!(code, Some(0)),
                other => panic!("the fixture must exit cleanly: {other:?}"),
            }
            assert!(!lane.alive());
        })
        .await
        .expect("shell fixture did not finish");
    }

    /// A 3-month-old CLI (e.g. 2.1.273) inside the compatibility window does
    /// not support `get_task_output`, predates `error_code` on control error
    /// responses, and may omit `interrupt_cancel_queued_v1` in capabilities.
    /// Verify the lane negotiates its peer profile and adapts every wire call.
    #[tokio::test]
    async fn older_cli_within_compat_window_adapts_interrupt_error_code_and_task_output() {
        tokio::time::timeout(Duration::from_secs(10), async {
            let script = r#"
while IFS= read -r line; do
    case "$line" in
        *'"subtype":"initialize"'*)
            id=$(printf '%s\n' "$line" | /usr/bin/sed -n 's/.*"request_id":"\([^"]*\)".*/\1/p')
            printf '{"type":"control_response","response":{"subtype":"success","request_id":"%s","response":{"claude_code_version":"2.1.273","capabilities":["msg_lifecycle_v1"]}}}\n' "$id"
            ;;
        *'"subtype":"interrupt"'*)
            id=$(printf '%s\n' "$line" | /usr/bin/sed -n 's/.*"request_id":"\([^"]*\)".*/\1/p')
            printf '{"type":"stream_event","event":{"interrupt_seen":%s}}\n' "$line"
            printf '{"type":"control_response","response":{"subtype":"success","request_id":"%s","response":{}}}\n' "$id"
            ;;
        *'"type":"user"'*)
            printf '{"type":"control_request","request_id":"u1","request":{"subtype":"mystery_old"}}\n'
            ;;
        *'"type":"control_response"'*)
            printf '{"type":"stream_event","event":{"answer_seen":%s}}\n' "$line"
            ;;
    esac
done
"#;
            let (events, mut receive) = mpsc::unbounded_channel();
            let lane = ClaudeProcess::new(move |event| {
                let _ = events.send(event);
            });
            lane.start(&fixture_input(script)).await.unwrap();
            lane.send_user(r#"{"type":"user","message":"hi"}"#.into())
                .await
                .unwrap();

            let peer = lane.peer_protocol();
            assert_eq!(peer.cli_version.as_deref(), Some("2.1.273"));
            assert_eq!(peer.compat_status(), CliCompatStatus::Compatible);
            assert!(!peer.supports_interrupt_cancel_queued());
            assert!(!peer.supports_control_error_code());
            assert!(!peer.supports_get_task_output());

            // 1. Unknown control_request answered WITHOUT `error_code`.
            let answer_line = match tokio::time::timeout(Duration::from_secs(5), receive.recv())
                .await
            {
                Ok(Some(Event::Message(line))) => line,
                other => panic!("expected echoed control_response: {other:?}"),
            };
            let answer = serde_json::from_str::<Value>(&answer_line).unwrap()["event"]
                ["answer_seen"]["response"]
                .clone();
            assert_eq!(answer["subtype"], json!("error"));
            assert!(
                answer.get("error_code").is_none(),
                "older CLI (< 2.1.332) must not receive error_code: {answer}"
            );

            // 2. interrupt() omits `cancel_queued` when capability is absent.
            lane.interrupt().await.unwrap();
            let intr_line = match tokio::time::timeout(Duration::from_secs(5), receive.recv()).await
            {
                Ok(Some(Event::Message(line))) => line,
                other => panic!("expected echoed interrupt: {other:?}"),
            };
            let intr = serde_json::from_str::<Value>(&intr_line).unwrap()["event"]
                ["interrupt_seen"]["request"]
                .clone();
            assert_eq!(intr["subtype"], json!("interrupt"));
            assert!(
                intr.get("cancel_queued").is_none(),
                "interrupt must omit cancel_queued when peer lacks capability: {intr}"
            );

            // 3. get_task_output() fails fast with a clear version error.
            let err = lane
                .get_task_output("task-1".into())
                .await
                .expect_err("2.1.273 does not support get_task_output");
            assert!(err.to_string().contains("2.1.273"), "{err}");
            assert!(err.to_string().contains("2.1.290"), "{err}");

            lane.close_input();
            assert!(matches!(
                receive.recv().await,
                Some(Event::Exit { code: Some(0), .. })
            ));
        })
        .await
        .expect("shell fixture did not finish");
    }

    /// Older CLIs that return an empty `initialize` payload still emit
    /// `claude_code_version` in `system/init`; the lane backfills its peer
    /// profile from that frame.
    #[tokio::test]
    async fn system_init_backfills_peer_protocol_when_initialize_payload_is_empty() {
        tokio::time::timeout(Duration::from_secs(10), async {
            let script = r#"
while IFS= read -r line; do
    case "$line" in
        *'"subtype":"initialize"'*)
            id=$(printf '%s\n' "$line" | /usr/bin/sed -n 's/.*"request_id":"\([^"]*\)".*/\1/p')
            printf '{"type":"control_response","response":{"subtype":"success","request_id":"%s","response":{}}}\n' "$id"
            ;;
        *'"type":"user"'*)
            printf '{"type":"system","subtype":"init","claude_code_version":"2.1.282","capabilities":["interrupt_cancel_queued_v1"]}\n'
            ;;
    esac
done
"#;
            let (events, mut receive) = mpsc::unbounded_channel();
            let lane = ClaudeProcess::new(move |event| {
                let _ = events.send(event);
            });
            lane.start(&fixture_input(script)).await.unwrap();
            lane.send_user(r#"{"type":"user","message":"hi"}"#.into())
                .await
                .unwrap();
            let _ = tokio::time::timeout(Duration::from_secs(5), receive.recv())
                .await
                .unwrap();

            let peer = lane.peer_protocol();
            assert_eq!(peer.cli_version.as_deref(), Some("2.1.282"));
            assert_eq!(peer.compat_status(), CliCompatStatus::Compatible);
            assert!(peer.supports_interrupt_cancel_queued());
            assert!(!peer.supports_get_task_output());
            assert!(!peer.supports_control_error_code());

            lane.close_input();
            let _ = receive.recv().await;
        })
        .await
        .expect("shell fixture did not finish");
    }
}

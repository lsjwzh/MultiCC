//! Native chat uses the same app-server protocol bridge as the compatibility
//! runtime. The WebSocket host owns the turn and checkpoints its thread ID.
use crate::cli_relay_bridge::RouterMcpSpec;
use crate::cli_relay_client::LocalRouterConfig;
use multicc_core::chat_turn_host::{Outcome, RunResult};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    ffi::OsString,
    fs, io,
    ops::ControlFlow,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, Command},
    sync::oneshot,
    time::timeout,
};

const START_TIMEOUT: Duration = Duration::from_secs(70);
const IDLE_TIMEOUT: Duration = Duration::from_secs(600);
const PROGRESS_NOTICE: Duration = Duration::from_secs(90);
const EXIT_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_FRAME: u64 = 4 * 1024 * 1024;
const TAIL_BYTES: usize = 8192;
pub const DEFAULT_PROVIDER_ID: &str = "codex-official";
pub const DEFAULT_PROVIDER_NAME: &str = "同 Codex 终端";

pub struct Launch {
    pub cwd: PathBuf,
    pub home: PathBuf,
    pub data_root: PathBuf,
    pub thread: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub proxy: Option<Managed>,
    pub artifact_env: Vec<(&'static str, OsString)>,
}

pub struct Managed {
    pub home: PathBuf,
    pub endpoint: String,
    pub token: String,
    pub subagent_model: Option<String>,
    /// 主线路流式空闲超时（毫秒），由网关按线路配置算好（缺省 90000）。
    pub stream_idle_timeout_ms: u64,
    /// 子代理线路的空闲超时；没有子代理时为 None。
    pub subagent_stream_idle_timeout_ms: Option<u64>,
}

pub enum Event {
    Thread(String),
    Frame(Value),
    Frames(Vec<Value>),
}

pub fn binary() -> OsString {
    crate::cli_bin::resolve_codex_bin()
}

pub fn valid_thread(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

pub async fn managed_home(home: &Path, session: &str) -> Result<PathBuf, String> {
    let prefix = session
        .to_ascii_lowercase()
        .trim_matches('-')
        .chars()
        .take(48)
        .collect::<String>();
    let prefix = if prefix.is_empty() {
        "session"
    } else {
        &prefix
    };
    let hash = format!("{:x}", Sha256::digest(session.as_bytes()));
    let home = home
        .join(".multicc")
        .join("codex-session-homes")
        .join(format!("{prefix}-{}", &hash[..20]));
    crate::blocking(move || {
        for path in [&home, &home.join("sessions")] {
            match fs::symlink_metadata(path) {
                Ok(metadata) if !metadata.is_dir() => {
                    return Err("codex_session_home_invalid".into())
                }
                Ok(_) => (),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    fs::create_dir_all(path).map_err(|error| error.to_string())?
                }
                Err(error) => return Err(error.to_string()),
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(path, fs::Permissions::from_mode(0o700))
                    .map_err(|error| error.to_string())?;
            }
        }
        match fs::symlink_metadata(home.join("auth.json")) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Ok(_) => return Err("codex_session_home_contains_provider_configuration".into()),
            Err(error) => return Err(error.to_string()),
        }
        // Codex persists project trust into CODEX_HOME/config.toml on its own;
        // that is session state, not provider configuration. Only a config that
        // would fight our `-c` routing (or a non-file/unparseable one) blocks a
        // resume.
        let config = home.join("config.toml");
        match fs::symlink_metadata(&config) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Ok(metadata) if metadata.file_type().is_file() => {
                match multicc_core::codex_session_config::config_state(&config) {
                    multicc_core::codex_session_config::ConfigState::Missing
                    | multicc_core::codex_session_config::ConfigState::ProviderFree => (),
                    _ => return Err("codex_session_home_contains_provider_configuration".into()),
                }
            }
            Ok(_) => return Err("codex_session_home_contains_provider_configuration".into()),
            Err(error) => return Err(error.to_string()),
        }
        Ok(home)
    })
    .await
}

impl Launch {
    pub fn relay_options(
        &self,
        prompt: &str,
    ) -> crate::codex_relay_client::CodexCliRelayTurnOptions {
        crate::codex_relay_client::CodexCliRelayTurnOptions {
            model: self.model.clone(),
            effort: self.effort.clone(),
            thread_id: self.thread.clone(),
            prompt: prompt.to_owned(),
        }
    }

    fn spawn(
        &self,
        router: Option<&LocalRouterConfig>,
        writer: Option<&multicc_core::writer_group::ChatWriter>,
    ) -> io::Result<Child> {
        let mut command = {
            let mut command = Command::new(std::env::current_exe()?);
            command
                .args([
                    "codex-app-bridge",
                    "--resident",
                    "--chat-host",
                    "--codex-bin",
                ])
                .arg(binary());
            if let Some(thread) = &self.thread {
                command.arg("--thread-id").arg(thread);
            }
            if let Some(effort) = &self.effort {
                command.arg("--effort").arg(effort);
            }
            command
        };
        command
            .current_dir(&self.cwd)
            .env_clear()
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .envs(self.artifact_env.iter().map(|(key, value)| (*key, value)));
        for key in [
            "PATH",
            "SystemRoot",
            "ComSpec",
            "PATHEXT",
            "LANG",
            "LC_ALL",
            "TMPDIR",
            "TMP",
            "TEMP",
            "CODEX_HOME",
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "NO_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
            "no_proxy",
            "SSL_CERT_FILE",
            "SSL_CERT_DIR",
        ] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        if let Some(vars) = multicc_core::desktop_guard::session_env(&self.data_root) {
            for (key, value) in vars {
                command.env(key, value);
            }
        }
        command.env(multicc_core::session_policy::CLI_NAME_ENV, "codex");
        if let Some(model) = &self.model {
            command.arg("--model").arg(model);
        }
        let flag = "--config";
        if let Some(hook_cfg) = multicc_core::desktop_guard::codex_hook_config(&self.data_root) {
            command.arg(flag).arg(hook_cfg);
        }
        if let Some(proxy) = &self.proxy {
            materialize_subagent_agents(&proxy.home, proxy.subagent_model.as_deref())?;
            let active_provider = resolve_proxy_model_provider(&proxy.home, self.thread.as_deref());
            for setting in proxy_config_settings(
                &proxy.endpoint,
                proxy.subagent_model.is_some(),
                active_provider,
                proxy.stream_idle_timeout_ms,
                proxy.subagent_stream_idle_timeout_ms,
            ) {
                command.arg(flag).arg(setting);
            }
            command
                .env("CODEX_HOME", &proxy.home)
                .env("MULTICC_CODEX_ROUTE_KEY", &proxy.token);
        }
        if let Some(router) = router {
            if !router.is_valid() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Invalid Codex turn Router MCP context",
                ));
            }
            let spec = RouterMcpSpec::native().map_err(io::Error::other)?;
            for setting in spec.codex_config_args() {
                command.arg(flag).arg(setting);
            }
            command.envs(router.process_env());
        }
        if self.proxy.is_some() || router.is_some() {
            for key in ["NO_PROXY", "no_proxy"] {
                let inherited = std::env::var(key).unwrap_or_default();
                command.env(key, format!("localhost,127.0.0.1,::1,{inherited}"));
            }
        }
        #[cfg(unix)]
        command.process_group(0);
        if let Some(writer) = writer {
            writer.inherit(&mut command);
        }
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
    }
}

const PROXY_PROVIDERS: &[&str] = &[
    "multicc_native",
    "custom",
    "multicc_official_relay",
    "multicc_relay",
    "multicc_sync",
];

fn find_thread_rollout(dir: &Path, suffix: &str, depth: usize) -> Option<PathBuf> {
    if depth == 0 {
        return None;
    }
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(found) = find_thread_rollout(&path, suffix, depth - 1) {
                return Some(found);
            }
        } else if path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|name| name.ends_with(suffix))
        {
            return Some(path);
        }
    }
    None
}

/// Newer Codex CLI rejects `thread/resume` when the thread's recorded
/// `model_provider` differs from the active `model_provider` (even if the
/// legacy provider is configured in `[model_providers.*]`). Detect legacy
/// MultiCC provider IDs from the rollout header so pre-`--no-node` threads
/// resume seamlessly through the same local proxy.
fn resolve_proxy_model_provider(home: &Path, thread: Option<&str>) -> &'static str {
    let Some(thread_id) = thread.filter(|id| valid_thread(id)) else {
        return "multicc_native";
    };
    let suffix = format!("{thread_id}.jsonl");
    let Some(rollout) = find_thread_rollout(&home.join("sessions"), &suffix, 5) else {
        return "multicc_native";
    };
    let Ok(file) = fs::File::open(rollout) else {
        return "multicc_native";
    };
    let mut line = String::new();
    if std::io::BufRead::read_line(&mut std::io::BufReader::new(file), &mut line).is_err() {
        return "multicc_native";
    }
    let Ok(meta) = serde_json::from_str::<Value>(&line) else {
        return "multicc_native";
    };
    let Some(provider) = meta["payload"]["model_provider"].as_str() else {
        return "multicc_native";
    };
    PROXY_PROVIDERS
        .iter()
        .copied()
        .find(|id| *id == provider)
        .unwrap_or("multicc_native")
}

const DEFAULT_STREAM_IDLE_TIMEOUT_MS: u64 = 90_000;

/// 线路空闲超时钳制：0 回默认 90 秒，其余钳制到 10 秒–600 秒。
/// 网关按线路配置已算好，这里再兜一层，防别的调用方传怪值。
fn stream_idle_timeout_value(ms: u64) -> u64 {
    if ms == 0 {
        DEFAULT_STREAM_IDLE_TIMEOUT_MS
    } else {
        ms.clamp(10_000, 600_000)
    }
}

/// Bind `multicc_native` and legacy rollout provider IDs (`custom`,
/// `multicc_official_relay`, `multicc_relay`, `multicc_sync`) to the same
/// local provider proxy so existing Codex threads created before `--no-node`
/// can resume without losing context.
fn proxy_config_settings(
    endpoint: &str,
    with_subagent: bool,
    active_provider: &str,
    stream_idle_timeout_ms: u64,
    subagent_stream_idle_timeout_ms: Option<u64>,
) -> Vec<String> {
    let mut settings = Vec::with_capacity(10 + PROXY_PROVIDERS.len() * 8);
    settings.push(format!("model_provider={}", json!(active_provider)));
    let base_url = json!(endpoint);
    let idle_ms = stream_idle_timeout_value(stream_idle_timeout_ms);
    let sub_idle_ms = subagent_stream_idle_timeout_ms
        .map(stream_idle_timeout_value)
        .unwrap_or(idle_ms);
    for id in PROXY_PROVIDERS {
        settings.push(format!("model_providers.{id}.name=\"MultiCC\""));
        settings.push(format!("model_providers.{id}.base_url={base_url}"));
        settings.push(format!("model_providers.{id}.wire_api=\"responses\""));
        settings.push(format!(
            "model_providers.{id}.env_key=\"MULTICC_CODEX_ROUTE_KEY\""
        ));
        settings.push(format!("model_providers.{id}.requires_openai_auth=false"));
        settings.push(format!("model_providers.{id}.request_max_retries=1"));
        settings.push(format!("model_providers.{id}.stream_max_retries=1"));
        settings.push(format!(
            "model_providers.{id}.stream_idle_timeout_ms={idle_ms}"
        ));
    }
    if with_subagent {
        let sub_url = json!(format!("{}/sub", endpoint.trim_end_matches('/')));
        settings.push("features.multi_agent=true".to_owned());
        settings.push("model_providers.cpr_subagent.name=\"MultiCC Subagent\"".to_owned());
        settings.push(format!("model_providers.cpr_subagent.base_url={sub_url}"));
        settings.push("model_providers.cpr_subagent.wire_api=\"responses\"".to_owned());
        settings
            .push("model_providers.cpr_subagent.env_key=\"MULTICC_CODEX_ROUTE_KEY\"".to_owned());
        settings.push("model_providers.cpr_subagent.requires_openai_auth=false".to_owned());
        settings.push("model_providers.cpr_subagent.request_max_retries=1".to_owned());
        settings.push("model_providers.cpr_subagent.stream_max_retries=1".to_owned());
        settings.push(format!(
            "model_providers.cpr_subagent.stream_idle_timeout_ms={sub_idle_ms}"
        ));
    }
    settings.push("cli_auth_credentials_store=\"file\"".to_owned());
    // Isolated per-session CODEX_HOME must not clone the ~100MB curated plugins
    // repository into every session's `.tmp/plugins` on startup.
    settings.push("features.plugins=false".to_owned());
    settings.push("features.remote_plugin=false".to_owned());
    settings
}

/// Codex retries `at capacity` sampling errors internally without emitting a
/// single protocol event, so a stalled turn is indistinguishable from a busy
/// one in the UI. Surface the wait instead of staying silent.
fn stalled_notice() -> Value {
    json!({
        "type": "system",
        "subtype": "warning",
        "message": "Codex 线路已 90 秒没有新的输出，可能正在上游排队或等待容量（at capacity）。如长时间无响应，可切换到其他线路。",
    })
}

fn materialize_subagent_agents(home: &Path, subagent_model: Option<&str>) -> io::Result<()> {
    const ROLES: &[(&str, &str, &str)] = &[
        (
            "default",
            "General-purpose subagent routed by MultiCC.",
            "Complete the delegated task and return a concise result to the parent agent.",
        ),
        (
            "worker",
            "Execution-focused subagent routed by MultiCC.",
            "Implement or verify the delegated task within the scope assigned by the parent agent.",
        ),
        (
            "explorer",
            "Read-heavy codebase explorer routed by MultiCC.",
            "Inspect only the requested scope and return concrete findings with file references.",
        ),
    ];
    let agents_dir = home.join("agents");
    let Some(model) = subagent_model.map(str::trim).filter(|s| !s.is_empty()) else {
        for (role, _, _) in ROLES {
            let _ = fs::remove_file(agents_dir.join(format!("{role}.toml")));
        }
        return Ok(());
    };
    fs::create_dir_all(&agents_dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&agents_dir, fs::Permissions::from_mode(0o700));
    }
    for (role, description, instructions) in ROLES {
        let body = format!(
            "name = {}\ndescription = {}\ndeveloper_instructions = {}\nmodel_provider = \"cpr_subagent\"\nmodel = {}\n",
            json!(role),
            json!(description),
            json!(instructions),
            json!(model),
        );
        fs::write(agents_dir.join(format!("{role}.toml")), body)?;
    }
    Ok(())
}

async fn stderr_tail(mut stderr: tokio::process::ChildStderr) -> Vec<u8> {
    let mut tail = Vec::new();
    let mut chunk = [0; 4096];
    while let Ok(count @ 1..) = stderr.read(&mut chunk).await {
        let discard = (tail.len() + count).saturating_sub(TAIL_BYTES);
        tail.drain(..discard);
        tail.extend_from_slice(&chunk[..count]);
    }
    tail
}

async fn stop(child: &mut Child) -> bool {
    let pid = child.id().unwrap_or_default();
    let stopped = match timeout(EXIT_TIMEOUT, child.wait()).await {
        Ok(result) => result.is_ok(),
        Err(_) => {
            let _ = child.start_kill();
            timeout(EXIT_TIMEOUT, child.wait())
                .await
                .is_ok_and(|result| result.is_ok())
        }
    };
    stopped && multicc_core::writer_group::stop_owned(pid).await
}

#[allow(dead_code)]
// kept: not reachable from the Rust front door yet; wiring lands with the remaining no-node batches
pub async fn run<F, Fut>(
    launch: Launch,
    prompt: &str,
    cancel: oneshot::Receiver<()>,
    emit: F,
) -> RunResult
where
    F: FnMut(Event) -> Fut,
    Fut: std::future::Future<Output = Result<(), String>>,
{
    run_bound(launch, prompt, cancel, None, emit, |_| async { Ok(()) }).await
}

#[allow(dead_code)]
// kept: not reachable from the Rust front door yet; wiring lands with the remaining no-node batches
pub async fn run_bound<F, Fut, Started, StartFuture>(
    launch: Launch,
    prompt: &str,
    cancel: oneshot::Receiver<()>,
    router: Option<&LocalRouterConfig>,
    mut emit: F,
    started: Started,
) -> RunResult
where
    F: FnMut(Event) -> Fut,
    Fut: std::future::Future<Output = Result<(), String>>,
    Started: FnOnce(i32) -> StartFuture,
    StartFuture: std::future::Future<Output = Result<(), String>>,
{
    run_owned(
        launch,
        prompt,
        cancel,
        router,
        None,
        |event| {
            let emitted = emit(event);
            async move { emitted.await.map(|()| ControlFlow::Continue(())) }
        },
        started,
    )
    .await
}

pub async fn run_owned<F, Fut, Started, StartFuture>(
    launch: Launch,
    prompt: &str,
    mut cancel: oneshot::Receiver<()>,
    router: Option<&LocalRouterConfig>,
    writer: Option<&multicc_core::writer_group::ChatWriter>,
    mut emit: F,
    started: Started,
) -> RunResult
where
    F: FnMut(Event) -> Fut,
    Fut: std::future::Future<Output = Result<ControlFlow<()>, String>>,
    Started: FnOnce(i32) -> StartFuture,
    StartFuture: std::future::Future<Output = Result<(), String>>,
{
    if !matches!(cancel.try_recv(), Err(oneshot::error::TryRecvError::Empty)) {
        return RunResult {
            outcome: Outcome::Cancelled,
            writer_stopped: true,
        };
    }
    let mut child = match launch.spawn(router, writer) {
        Ok(child) => child,
        Err(error) => {
            return RunResult {
                outcome: Outcome::Failed(format!("Codex bridge spawn failed: {error}")),
                writer_stopped: true,
            }
        }
    };
    let pid = child
        .id()
        .and_then(|pid| i32::try_from(pid).ok())
        .unwrap_or_default();
    if let Err(error) = started(pid).await {
        return RunResult {
            outcome: Outcome::Failed(error),
            writer_stopped: stop(&mut child).await,
        };
    }
    let input = child.stdin.take().expect("piped stdin");
    let mut output = BufReader::new(child.stdout.take().expect("piped stdout"));
    let mut stderr = tokio::spawn(stderr_tail(child.stderr.take().expect("piped stderr")));
    let request = json!({"text":prompt}).to_string() + "\n";
    let mut decoder = Decoder::default();
    let mut line = Vec::new();
    let mut resident_input = None;
    let mut outcome = {
        let write = async move {
            let mut input = input;
            input.write_all(request.as_bytes()).await?;
            Ok::<_, io::Error>(Some(input))
        };
        tokio::pin!(write);
        let mut sent = false;
        let startup = tokio::time::sleep(START_TIMEOUT);
        tokio::pin!(startup);
        let notice = tokio::time::sleep(PROGRESS_NOTICE);
        tokio::pin!(notice);
        let mut noticed = false;
        loop {
            let mut frame = (&mut output).take(MAX_FRAME + 1);
            let next = tokio::select! {
                biased;
                _ = &mut cancel => break Outcome::Cancelled,
                _ = &mut startup, if !sent => break Outcome::Failed("Codex app-server startup timed out".into()),
                _ = &mut notice, if !noticed => {
                    noticed = true;
                    match emit(Event::Frame(stalled_notice())).await {
                        Ok(ControlFlow::Continue(())) => continue,
                        Ok(ControlFlow::Break(())) => break Outcome::WaitingForUser,
                        Err(error) => break Outcome::Failed(error),
                    }
                }
                result = &mut write, if decoder.ready && !sent => {
                    match result {
                        Ok(input) => { resident_input = input; sent = true; continue; }
                        Err(error) => break Outcome::Failed(format!("Codex bridge stdin failed: {error}")),
                    }
                }
                result = timeout(IDLE_TIMEOUT, frame.read_until(b'\n', &mut line)) => result,
            };
            match next {
                Ok(Ok(0)) => {
                    break Outcome::Failed(decoder.error.take().unwrap_or_else(|| {
                        "Codex bridge exited before completing the turn".into()
                    }))
                }
                Ok(Ok(_)) if line.len() as u64 <= MAX_FRAME => (),
                Ok(Ok(_)) => {
                    break Outcome::Failed(
                        "Codex bridge frame exceeded the chat output limit".into(),
                    )
                }
                Ok(Err(error)) => {
                    break Outcome::Failed(format!("Codex bridge stdout failed: {error}"))
                }
                Err(_) => {
                    break Outcome::Failed(
                        "Codex app-server produced no events before the idle deadline".into(),
                    )
                }
            }
            let frame = multicc_core::json_lenient::from_slice::<Value>(&line);
            line.clear();
            if !noticed {
                notice
                    .as_mut()
                    .reset(tokio::time::Instant::now() + PROGRESS_NOTICE);
            }
            let Ok(frame) = frame else {
                break Outcome::Failed("Codex bridge returned an invalid event".into());
            };
            let event = decoder.decode(frame);
            match event {
                Ok(Some(event)) => match emit(event).await {
                    Ok(ControlFlow::Continue(())) => (),
                    Ok(ControlFlow::Break(())) => break Outcome::WaitingForUser,
                    Err(error) => break Outcome::Failed(error),
                },
                Ok(None) => (),
                Err(outcome) => break outcome,
            }
        }
    };
    // Closing the resident bridge input asks it to stop the app-server and
    // flush the native rollout before the host can admit the next turn.
    drop(resident_input);
    drop(output);
    let writer_stopped = stop(&mut child).await;
    match timeout(Duration::from_secs(1), &mut stderr).await {
        Ok(Ok(tail)) => {
            if let Outcome::Failed(error) = &mut outcome {
                let tail = String::from_utf8_lossy(&tail);
                let tail = multicc_core::api_error_policy::clean_stderr_tail(&tail);
                if !tail.is_empty() {
                    error.push('\n');
                    error.push_str(&tail);
                }
            }
        }
        Err(_) => stderr.abort(),
        _ => (),
    }
    if !writer_stopped && matches!(outcome, Outcome::Result(_)) {
        outcome = Outcome::Failed("Codex process did not release the native thread".into());
    }
    if let Outcome::Failed(error) = &mut outcome {
        if let Some(proxy) = &launch.proxy {
            *error = error.replace(&proxy.token, "[redacted]");
        }
        if let Some(router) = router {
            *error = error.replace(&router.capability, "[redacted]");
        }
    }
    RunResult {
        outcome,
        writer_stopped,
    }
}

#[derive(Default)]
pub struct Decoder {
    ready: bool,
    turn_id: Option<String>,
    deltas: HashSet<String>,
    usage: Value,
    first_request: Option<multicc_core::auto_context_rollover::RequestUsageSnapshot>,
    last_request: Option<multicc_core::auto_context_rollover::RequestUsageSnapshot>,
    request_count: u32,
    error: Option<String>,
}

impl Decoder {
    pub fn decode_relay(&mut self, frame: Value) -> Result<Option<Event>, Outcome> {
        if frame["method"] == "thread/started" && !self.ready {
            return self.decode(json!({
                "method": "multicc/chat_thread_ready",
                "params": {"threadId": frame["params"]["thread"]["id"]},
            }));
        }
        self.decode(frame)
    }

    fn decode(&mut self, frame: Value) -> Result<Option<Event>, Outcome> {
        let params = &frame["params"];
        let item = &params["item"];
        let turn = &params["turn"];
        let method = frame["method"].as_str().unwrap_or("");
        if method.starts_with("item/")
            && self
                .turn_id
                .as_deref()
                .is_none_or(|id| params["turnId"].as_str().is_some_and(|source| source != id))
        {
            return Ok(None);
        }
        let event = match method {
            "multicc/chat_thread_ready" => {
                let id = params["threadId"]
                    .as_str()
                    .filter(|id| valid_thread(id))
                    .ok_or_else(|| {
                        Outcome::Failed("Codex app-server returned an invalid thread ID".into())
                    })?;
                self.ready = true;
                return Ok(Some(Event::Thread(id.into())));
            }
            "turn/started" => {
                self.turn_id = turn["id"].as_str().map(String::from);
                return Ok(None);
            }
            "item/tool/requestUserInput" if !frame["id"].is_null() => {
                let Some(mut question) = user_input_signal(params) else {
                    return Ok(None);
                };
                question["nativeRequestId"] = frame["id"].clone();
                question
            }
            "item/agentMessage/delta" => {
                if let Some(id) = params["itemId"].as_str() {
                    self.deltas.insert(id.into());
                }
                text_frame(&params["delta"])
            }
            "item/completed" if item["type"] == "agentMessage" => {
                if item["id"].as_str().is_some_and(|id| self.deltas.remove(id)) {
                    return Ok(None);
                }
                text_frame(&item["text"])
            }
            "item/started" if item["type"] == "commandExecution" => command_frame(item),
            "item/commandExecution/outputDelta" => {
                let delta = params["delta"].as_str().unwrap_or("");
                let item_id = params["itemId"].as_str().unwrap_or("");
                if delta.is_empty() || item_id.is_empty() {
                    return Ok(None);
                }
                json!({
                    "type": "command_output",
                    "tool_use_id": item_id,
                    "delta": delta,
                })
            }
            "item/completed" if item["type"] == "commandExecution" => {
                command_result(item, "aggregatedOutput", "exitCode")
            }
            "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
                let delta = params["delta"].as_str().unwrap_or("");
                if delta.is_empty() {
                    return Ok(None);
                }
                json!({
                    "type": "reasoning",
                    "id": params["itemId"].as_str().unwrap_or("codex_reasoning"),
                    "text": delta,
                    "snapshot": false,
                })
            }
            "item/completed" if item["type"] == "reasoning" => {
                let text = reasoning_item_text(item);
                if text.is_empty() {
                    return Ok(None);
                }
                json!({
                    "type": "reasoning",
                    "id": item["id"].as_str().unwrap_or("codex_reasoning"),
                    "text": text,
                    "snapshot": true,
                })
            }
            "item/started" if item["type"] == "fileChange" => file_change_frame(item),
            "item/completed" if item["type"] == "fileChange" => file_change_result(item),
            "item/started" if item["type"] == "mcpToolCall" => mcp_tool_frame(item),
            "item/completed" if item["type"] == "mcpToolCall" => mcp_tool_result(item),
            "item/started" if item["type"] == "webSearch" => web_search_frame(item),
            "item/completed" if item["type"] == "webSearch" => web_search_result(item),
            "item/started" | "item/updated" | "item/completed"
                if matches!(item["type"].as_str(), Some("todo_list" | "todoList")) =>
            {
                let active_next = method != "item/completed";
                let Some(steps) = normalize_plan_steps(&item["items"], active_next) else {
                    return Ok(None);
                };
                let id = item["id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("codex_todo_list");
                return Ok(Some(Event::Frames(steps_frames(id, steps, None))));
            }
            "turn/plan/updated"
                if self
                    .turn_id
                    .as_deref()
                    .is_none_or(|id| params["turnId"].as_str().is_none_or(|src| src == id)) =>
            {
                let Some(steps) = normalize_plan_steps(&params["plan"], false) else {
                    return Ok(None);
                };
                let id = params["turnId"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(|t| format!("codex_plan_{t}"))
                    .unwrap_or_else(|| "codex_plan".into());
                return Ok(Some(Event::Frames(steps_frames(
                    &id,
                    steps,
                    params["explanation"].as_str(),
                ))));
            }
            "thread/tokenUsage/updated"
                if self
                    .turn_id
                    .as_deref()
                    .is_some_and(|id| params["turnId"] == id) =>
            {
                self.add_usage(&params["tokenUsage"]);
                return Ok(None);
            }
            "error" => {
                self.error = params["error"]["message"]
                    .as_str()
                    .or_else(|| params["message"].as_str())
                    .map(String::from);
                return Ok(None);
            }
            "turn/completed" if self.turn_id.as_deref().is_some_and(|id| turn["id"] == id) => {
                return Err(match turn["status"].as_str() {
                    Some("completed") => completion(
                        self.usage.take(),
                        self.first_request.take(),
                        self.last_request.take(),
                        std::mem::take(&mut self.request_count),
                    ),
                    Some("interrupted") => Outcome::Cancelled,
                    status => Outcome::Failed(
                        turn["error"]["message"]
                            .as_str()
                            .map(String::from)
                            .or_else(|| self.error.take())
                            .unwrap_or_else(|| {
                                format!("Codex turn {}", status.unwrap_or("failed"))
                            }),
                    ),
                })
            }
            _ => return Ok(None),
        };
        Ok(Some(Event::Frame(event)))
    }

    fn add_usage(&mut self, usage: &Value) {
        let last = usage
            .get("last")
            .filter(|row| row.is_object())
            .or_else(|| usage.get("total"))
            .unwrap_or(usage);
        let get = |key: &str| last[key].as_u64().unwrap_or(0);
        let cached = get("cachedInputTokens");
        let fresh = get("inputTokens").saturating_sub(cached);
        let write = get("cacheWriteInputTokens");
        let output = get("outputTokens");
        let snapshot = multicc_core::auto_context_rollover::RequestUsageSnapshot::from_counts(
            fresh, cached, write, output,
        );
        if snapshot.context_tokens > 0 || output > 0 {
            if self.first_request.is_none() {
                self.first_request = Some(snapshot.clone());
            }
            self.last_request = Some(snapshot);
            self.request_count = self.request_count.saturating_add(1);
        }
        for (key, count) in [
            ("input_tokens", fresh),
            ("cached_input_tokens", cached),
            ("cache_read_input_tokens", cached),
            ("cache_creation_input_tokens", write),
            ("output_tokens", output),
            ("reasoning_output_tokens", get("reasoningOutputTokens")),
        ] {
            let previous = self.usage[key].as_u64().unwrap_or(0);
            self.usage[key] = json!(previous.saturating_add(count));
        }
        if usage["modelContextWindow"].is_number() {
            self.usage["model_context_window"] = usage["modelContextWindow"].clone();
        }
    }
}

fn user_input_signal(params: &Value) -> Option<Value> {
    let questions = params["questions"].as_array()?;
    let first = questions.first()?;
    let question = [first["header"].as_str(), first["question"].as_str()]
        .into_iter()
        .flatten()
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    if question.is_empty() {
        return None;
    }
    let options = first["options"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|option| option["label"].as_str())
        .filter(|label| !label.is_empty())
        .collect::<Vec<_>>();
    let fallback = questions
        .iter()
        .map(|item| {
            let mut rows = Vec::new();
            if let Some(header) = item["header"].as_str().filter(|header| !header.is_empty()) {
                rows.push(format!("**{header}**"));
            }
            if let Some(question) = item["question"].as_str() {
                rows.push(question.to_owned());
            }
            for option in item["options"].as_array().into_iter().flatten() {
                if let Some(label) = option["label"].as_str() {
                    let row = match option["description"]
                        .as_str()
                        .filter(|description| !description.is_empty())
                    {
                        Some(description) => format!("  - {label}：{description}"),
                        None => format!("  - {label}"),
                    };
                    rows.push(row);
                }
            }
            rows.join("\n")
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    Some(json!({
        "type": "user_input_signal",
        "toolName": "request_user_input",
        "question": question,
        "options": options,
        "allowMultiple": false,
        "fallbackText": fallback,
    }))
}

fn text_frame(text: &Value) -> Value {
    json!({"type":"assistant","message":{"content":[{"type":"text","text":text}]}})
}

fn completion(
    mut usage: Value,
    first_request: Option<multicc_core::auto_context_rollover::RequestUsageSnapshot>,
    last_request: Option<multicc_core::auto_context_rollover::RequestUsageSnapshot>,
    request_count: u32,
) -> Outcome {
    if !usage.is_object() {
        usage = json!({});
    }
    if !usage.as_object().expect("usage object").is_empty() {
        for key in ["cache_creation_input_tokens", "reasoning_output_tokens"] {
            if usage.get(key).is_none() {
                usage[key] = json!(0);
            }
        }
        if usage.get("total_tokens").is_none() {
            let total = [
                "input_tokens",
                "cache_read_input_tokens",
                "cache_creation_input_tokens",
                "output_tokens",
            ]
            .into_iter()
            .fold(0_u64, |sum, key| {
                sum.saturating_add(usage[key].as_u64().unwrap_or(0))
            });
            usage["total_tokens"] = json!(total);
        }
        if let Some(last) = last_request {
            usage["context_tokens"] = json!(last.context_tokens);
            usage["request_count"] = json!(request_count);
            usage["last_request_usage"] = json!(last);
            if let Some(first) = first_request {
                usage["first_request_usage"] = json!(first);
            }
        }
    }
    Outcome::Result(json!({"type":"result","subtype":"success","is_error":false,"usage":usage}))
}

fn command_frame(item: &Value) -> Value {
    json!({"type":"assistant","message":{"content":[{
        "type":"tool_use","id":item["id"],"name":"Bash","input":{"command":item["command"]}
    }]}})
}

fn command_result(item: &Value, output: &str, exit: &str) -> Value {
    json!({"type":"user","message":{"content":[{
        "type":"tool_result","tool_use_id":item["id"],"content":item[output],
        "is_error":item["status"]=="failed" || item[exit].as_i64().is_some_and(|code| code != 0)
    }]}})
}

fn reasoning_item_text(item: &Value) -> String {
    if let Some(summary) = item.get("summary").and_then(Value::as_array) {
        let joined = summary
            .iter()
            .filter_map(|part| {
                part.as_str()
                    .or_else(|| part.get("text").and_then(Value::as_str))
            })
            .collect::<Vec<_>>()
            .join("\n");
        if !joined.trim().is_empty() {
            return joined;
        }
    }
    item.get("text")
        .or_else(|| item.get("content"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

fn file_change_paths(item: &Value) -> Vec<String> {
    item.get("changes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|change| {
            change
                .get("path")
                .or_else(|| change.get("filePath"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
        })
        .collect()
}

fn file_change_frame(item: &Value) -> Value {
    let paths = file_change_paths(item);
    let first = paths.first().cloned().unwrap_or_default();
    json!({"type":"assistant","message":{"content":[{
        "type":"tool_use","id":item["id"],"name":"Edit",
        "input":{"file_path":first,"files":paths}
    }]}})
}

fn file_change_result(item: &Value) -> Value {
    let failed = matches!(item["status"].as_str(), Some("failed" | "declined"));
    let paths = file_change_paths(item);
    let summary = if failed {
        item.get("error")
            .and_then(|e| {
                e.as_str()
                    .or_else(|| e.get("message").and_then(Value::as_str))
            })
            .unwrap_or("file change failed")
            .to_owned()
    } else if paths.is_empty() {
        "updated".to_owned()
    } else {
        format!("updated {} file(s): {}", paths.len(), paths.join(", "))
    };
    json!({"type":"user","message":{"content":[{
        "type":"tool_result","tool_use_id":item["id"],"content":summary,"is_error":failed
    }]}})
}

fn mcp_tool_frame(item: &Value) -> Value {
    let server = item["server"].as_str().unwrap_or("mcp");
    let tool = item["tool"].as_str().unwrap_or("call");
    let input = item
        .get("arguments")
        .filter(|v| v.is_object())
        .cloned()
        .unwrap_or_else(|| json!({}));
    json!({"type":"assistant","message":{"content":[{
        "type":"tool_use","id":item["id"],"name":format!("mcp__{server}__{tool}"),"input":input
    }]}})
}

fn mcp_tool_result(item: &Value) -> Value {
    let failed = item["status"] == "failed" || !item["error"].is_null();
    let content = if failed {
        item.get("error")
            .and_then(|e| {
                e.as_str()
                    .or_else(|| e.get("message").and_then(Value::as_str))
            })
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| item["error"].to_string())
    } else if let Some(result) = item.get("result") {
        if let Some(s) = result.as_str() {
            s.to_owned()
        } else {
            result.to_string()
        }
    } else {
        "ok".to_owned()
    };
    json!({"type":"user","message":{"content":[{
        "type":"tool_result","tool_use_id":item["id"],"content":content,"is_error":failed
    }]}})
}

fn web_search_frame(item: &Value) -> Value {
    let query = item
        .get("query")
        .or_else(|| item.get("action").and_then(|a| a.get("query")))
        .and_then(Value::as_str)
        .unwrap_or("");
    json!({"type":"assistant","message":{"content":[{
        "type":"tool_use","id":item["id"],"name":"WebSearch","input":{"query":query}
    }]}})
}

fn web_search_result(item: &Value) -> Value {
    let failed = item["status"] == "failed";
    json!({"type":"user","message":{"content":[{
        "type":"tool_result","tool_use_id":item["id"],
        "content": if failed { "web search failed" } else { "search completed" },
        "is_error": failed
    }]}})
}

fn normalize_plan_status(raw: &str) -> &'static str {
    if raw.eq_ignore_ascii_case("done") || raw.eq_ignore_ascii_case("completed") {
        "done"
    } else if raw.eq_ignore_ascii_case("in_progress")
        || raw.eq_ignore_ascii_case("inprogress")
        || raw.eq_ignore_ascii_case("running")
        || raw.eq_ignore_ascii_case("active")
    {
        "in_progress"
    } else if raw.eq_ignore_ascii_case("failed") || raw.eq_ignore_ascii_case("error") {
        "failed"
    } else if raw.eq_ignore_ascii_case("skipped")
        || raw.eq_ignore_ascii_case("cancelled")
        || raw.eq_ignore_ascii_case("canceled")
    {
        "skipped"
    } else {
        "pending"
    }
}

fn normalize_plan_steps(raw: &Value, mark_first_uncompleted_active: bool) -> Option<Vec<Value>> {
    let entries = raw.as_array()?;
    let mut steps = Vec::new();
    let mut saw_active = false;
    for entry in entries {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        let title = obj
            .get("step")
            .or_else(|| obj.get("title"))
            .or_else(|| obj.get("text"))
            .or_else(|| obj.get("content"))
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if title.is_empty() {
            continue;
        }
        let status = if let Some(st_raw) = obj
            .get("status")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let st = normalize_plan_status(st_raw);
            if st == "in_progress" {
                saw_active = true;
            }
            st
        } else if obj.get("completed") == Some(&Value::Bool(true)) {
            "done"
        } else if mark_first_uncompleted_active && !saw_active {
            saw_active = true;
            "in_progress"
        } else {
            "pending"
        };
        steps.push(json!({ "title": title, "status": status }));
    }
    (!steps.is_empty()).then_some(steps)
}

fn steps_frames(id: &str, steps: Vec<Value>, explanation: Option<&str>) -> Vec<Value> {
    let mut input = json!({ "steps": steps });
    if let Some(exp) = explanation.map(str::trim).filter(|s| !s.is_empty()) {
        input["explanation"] = json!(exp);
    }
    vec![
        json!({"type":"assistant","message":{"content":[{
            "type":"tool_use","id":id,"name":"update_steps","input":input
        }]}}),
        json!({"type":"user","message":{"content":[{
            "type":"tool_result","tool_use_id":id,"content":"OK","is_error":false
        }]}}),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn managed_home_allows_project_trust_and_rejects_provider_configuration() {
        let root = std::env::temp_dir()
            .join(multicc_core::random_id::prefixed_id("codex-managed-home-test").unwrap());
        let home = managed_home(&root, "session").await.unwrap();
        let trust = "[projects.\"/work\"]\ntrust_level = \"trusted\"\n";
        fs::write(home.join("config.toml"), trust).unwrap();
        assert_eq!(managed_home(&root, "session").await.unwrap(), home);
        assert_eq!(fs::read_to_string(home.join("config.toml")).unwrap(), trust);

        // Other session-local CLI state (e.g. the user's tui flag) is harmless.
        fs::write(
            home.join("config.toml"),
            format!("{trust}[tui]\nscreen_reader_detection_done = true\n"),
        )
        .unwrap();
        assert_eq!(managed_home(&root, "session").await.unwrap(), home);

        let error = "codex_session_home_contains_provider_configuration";
        fs::write(home.join("config.toml"), "model_provider = 'custom'\n").unwrap();
        assert_eq!(managed_home(&root, "session").await.unwrap_err(), error);
        fs::remove_file(home.join("config.toml")).unwrap();
        fs::write(home.join("auth.json"), "{}").unwrap();
        assert_eq!(managed_home(&root, "session").await.unwrap_err(), error);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn app_server_plan_update_translates_to_update_steps_frames() {
        let mut decoder = Decoder::default();
        assert!(decoder
            .decode(json!({"method":"turn/started","params":{"turn":{"id":"turn_42"}}}))
            .ok()
            .expect("turn/started ok")
            .is_none());
        let event = decoder
            .decode(json!({
                "method": "turn/plan/updated",
                "params": {
                    "threadId": "th_1",
                    "turnId": "turn_42",
                    "explanation": "按三步推进",
                    "plan": [
                        { "step": "分析日志", "status": "completed" },
                        { "step": "修改适配器", "status": "inProgress" },
                        { "step": "运行测试", "status": "pending" }
                    ]
                }
            }))
            .ok()
            .expect("turn/plan/updated ok")
            .expect("expected plan frames");
        let Event::Frames(frames) = event else {
            panic!("expected Event::Frames");
        };
        assert_eq!(frames.len(), 2);
        let block = &frames[0]["message"]["content"][0];
        assert_eq!(block["type"], "tool_use");
        assert_eq!(block["id"], "codex_plan_turn_42");
        assert_eq!(block["name"], "update_steps");
        assert_eq!(block["input"]["explanation"], "按三步推进");
        assert_eq!(
            block["input"]["steps"],
            json!([
                { "title": "分析日志", "status": "done" },
                { "title": "修改适配器", "status": "in_progress" },
                { "title": "运行测试", "status": "pending" }
            ])
        );
        assert_eq!(
            frames[1]["message"]["content"][0]["tool_use_id"],
            "codex_plan_turn_42"
        );
    }

    #[test]
    fn proxy_config_uses_per_provider_stream_idle_timeout() {
        // Web2API 这类整段生成完才回数据的线路放宽到 240 秒，子代理线路单独 120 秒。
        let settings = proxy_config_settings(
            "http://127.0.0.1:43210",
            true,
            "custom",
            240_000,
            Some(120_000),
        );
        assert!(
            settings.contains(&"model_providers.custom.stream_idle_timeout_ms=240000".to_owned())
        );
        assert!(settings
            .contains(&"model_providers.cpr_subagent.stream_idle_timeout_ms=120000".to_owned()));
        // 0 回默认 90 秒；子代理没给值时跟主线路一致。
        let fallback = proxy_config_settings("http://127.0.0.1:43210", true, "custom", 0, None);
        assert!(
            fallback.contains(&"model_providers.custom.stream_idle_timeout_ms=90000".to_owned())
        );
        assert!(fallback
            .contains(&"model_providers.cpr_subagent.stream_idle_timeout_ms=90000".to_owned()));
        // 超上限钳制到 600 秒。
        let clamped =
            proxy_config_settings("http://127.0.0.1:43210", false, "custom", 9_999_999, None);
        assert!(
            clamped.contains(&"model_providers.custom.stream_idle_timeout_ms=600000".to_owned())
        );
    }

    #[test]
    fn proxy_config_registers_native_and_legacy_rollout_providers() {
        let settings = proxy_config_settings(
            "http://127.0.0.1:43210",
            false,
            "multicc_native",
            90_000,
            None,
        );
        assert!(settings.contains(&"model_provider=\"multicc_native\"".to_owned()));
        assert!(settings.contains(&"features.plugins=false".to_owned()));
        assert!(settings.contains(&"features.remote_plugin=false".to_owned()));
        for id in [
            "multicc_native",
            "custom",
            "multicc_official_relay",
            "multicc_relay",
            "multicc_sync",
        ] {
            assert!(settings.contains(&format!(
                "model_providers.{id}.base_url=\"http://127.0.0.1:43210\""
            )));
            assert!(settings.contains(&format!("model_providers.{id}.wire_api=\"responses\"")));
            // Codex must surface capacity stalls to the turn instead of
            // sleeping through its default five-minute stream backoff.
            assert!(settings.contains(&format!("model_providers.{id}.request_max_retries=1")));
            assert!(settings.contains(&format!("model_providers.{id}.stream_max_retries=1")));
            assert!(settings.contains(&format!(
                "model_providers.{id}.stream_idle_timeout_ms=90000"
            )));
        }
        assert!(!settings.iter().any(|s| s.contains("cpr_subagent")));

        let sub_settings = proxy_config_settings(
            "http://127.0.0.1:43210",
            true,
            "custom",
            90_000,
            Some(90_000),
        );
        assert!(sub_settings.contains(&"model_provider=\"custom\"".to_owned()));
        assert!(sub_settings.contains(&"features.multi_agent=true".to_owned()));
        assert!(sub_settings.contains(
            &"model_providers.cpr_subagent.base_url=\"http://127.0.0.1:43210/sub\"".to_owned()
        ));
        assert!(
            sub_settings.contains(&"model_providers.cpr_subagent.stream_max_retries=1".to_owned())
        );
        assert!(sub_settings
            .contains(&"model_providers.cpr_subagent.stream_idle_timeout_ms=90000".to_owned()));

        let tmp = std::env::temp_dir().join(format!(
            "multicc-codex-subagent-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        materialize_subagent_agents(&tmp, Some("gpt-sub-mini")).unwrap();
        for role in ["default", "worker", "explorer"] {
            let content =
                std::fs::read_to_string(tmp.join("agents").join(format!("{role}.toml"))).unwrap();
            assert!(content.contains("model_provider = \"cpr_subagent\""));
            assert!(content.contains("model = \"gpt-sub-mini\""));
        }
        materialize_subagent_agents(&tmp, None).unwrap();
        assert!(!tmp.join("agents/default.toml").exists());

        // Legacy rollout header switches active model_provider to match thread.
        let rollout_dir = tmp.join("sessions/2026/12/06");
        std::fs::create_dir_all(&rollout_dir).unwrap();
        std::fs::write(
            rollout_dir.join("rollout-2026-12-06T21-32-57-thread-legacy-1.jsonl"),
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"thread-legacy-1\",\"model_provider\":\"custom\"}}\n",
        )
        .unwrap();
        assert_eq!(
            resolve_proxy_model_provider(&tmp, Some("thread-legacy-1")),
            "custom"
        );
        assert_eq!(
            resolve_proxy_model_provider(&tmp, Some("thread-unknown")),
            "multicc_native"
        );
        assert_eq!(resolve_proxy_model_provider(&tmp, None), "multicc_native");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn stalled_codex_turn_surfaces_waiting_state() {
        let frame = stalled_notice();
        assert_eq!(frame["type"], "system");
        assert_eq!(frame["subtype"], "warning");
        let message = frame["message"].as_str().expect("warning message");
        assert!(message.contains("90 秒"));
        assert!(message.contains("at capacity"));
    }

    #[test]
    fn app_server_reasoning_file_change_mcp_and_command_output_translate() {
        let mut decoder = Decoder::default();
        assert!(decoder
            .decode(json!({"method": "turn/started", "params": {"turn": {"id": "turn_7"}}}))
            .ok()
            .unwrap()
            .is_none());

        let Event::Frame(reason) = decoder
            .decode(json!({
                "method": "item/reasoning/summaryTextDelta",
                "params": {"turnId": "turn_7", "itemId": "r_1", "delta": "Checking build logs"}
            }))
            .ok()
            .unwrap()
            .expect("reasoning delta frame")
        else {
            panic!("expected reasoning frame");
        };
        assert_eq!(reason["type"], "reasoning");
        assert_eq!(reason["text"], "Checking build logs");

        let Event::Frame(cmd_out) = decoder
            .decode(json!({
                "method": "item/commandExecution/outputDelta",
                "params": {"turnId": "turn_7", "itemId": "cmd_1", "delta": "running 12 tests\n"}
            }))
            .ok()
            .unwrap()
            .expect("command output delta frame")
        else {
            panic!("expected command_output frame");
        };
        assert_eq!(cmd_out["type"], "command_output");
        assert_eq!(cmd_out["tool_use_id"], "cmd_1");

        let Event::Frame(fc) = decoder
            .decode(json!({
                "method": "item/started",
                "params": {
                    "turnId": "turn_7",
                    "item": {"id": "fc_1", "type": "fileChange", "changes": [{"path": "src/main.rs"}]}
                }
            }))
            .ok()
            .unwrap()
            .expect("fileChange start")
        else {
            panic!("expected fileChange tool_use");
        };
        assert_eq!(fc["message"]["content"][0]["name"], "Edit");
        assert_eq!(
            fc["message"]["content"][0]["input"]["file_path"],
            "src/main.rs"
        );

        let Event::Frame(mcp) = decoder
            .decode(json!({
                "method": "item/started",
                "params": {
                    "turnId": "turn_7",
                    "item": {"id": "mcp_1", "type": "mcpToolCall", "server": "multicc_router", "tool": "dispatch_task", "arguments": {"target": "release"}}
                }
            }))
            .ok()
            .unwrap()
            .expect("mcp start")
        else {
            panic!("expected mcp tool_use");
        };
        assert_eq!(
            mcp["message"]["content"][0]["name"],
            "mcp__multicc_router__dispatch_task"
        );
    }

    #[test]
    fn multi_request_token_usage_preserves_single_request_watermark_separately_from_turn_total() {
        let mut decoder = Decoder::default();
        assert!(decoder
            .decode(json!({"method": "turn/started", "params": {"turn": {"id": "turn_9"}}}))
            .ok()
            .unwrap()
            .is_none());

        // Simulate 3 sequential model round-trips in a single turn (total input ~310K, last request ~105K).
        for (input, cached, out) in [
            (100_000_u64, 98_000_u64, 300_u64),
            (102_500_u64, 100_000_u64, 400_u64),
            (105_000_u64, 103_000_u64, 500_u64),
        ] {
            assert!(decoder
                .decode(json!({
                    "method": "thread/tokenUsage/updated",
                    "params": {
                        "turnId": "turn_9",
                        "tokenUsage": {
                            "modelContextWindow": 258_400,
                            "last": {
                                "inputTokens": input,
                                "cachedInputTokens": cached,
                                "outputTokens": out
                            }
                        }
                    }
                }))
                .ok()
                .unwrap()
                .is_none());
        }

        let Err(Outcome::Result(result)) = decoder.decode(json!({
            "method": "turn/completed",
            "params": {"turn": {"id": "turn_9", "status": "completed"}}
        })) else {
            panic!("expected completion outcome");
        };
        let usage = &result["usage"];
        // Cumulative turn totals remain intact for billing/stats:
        assert_eq!(usage["input_tokens"], 2000 + 2500 + 2000);
        assert_eq!(usage["cache_read_input_tokens"], 98_000 + 100_000 + 103_000);
        assert_eq!(usage["output_tokens"], 1200);
        // Single-request watermark is NOT inflated by 3x tool round-trips:
        assert_eq!(usage["context_tokens"], 105_000);
        assert_eq!(usage["request_count"], 3);
        assert_eq!(usage["first_request_usage"]["contextTokens"], 100_000);
        assert_eq!(usage["first_request_usage"]["cacheReadTokens"], 98_000);
        assert_eq!(usage["last_request_usage"]["contextTokens"], 105_000);
        assert_eq!(usage["last_request_usage"]["cacheReadTokens"], 103_000);
        assert_eq!(usage["model_context_window"], 258_400);
    }
}

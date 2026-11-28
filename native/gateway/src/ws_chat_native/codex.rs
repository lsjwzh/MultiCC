//! Native chat uses the same app-server protocol bridge as the compatibility
//! runtime. The WebSocket host owns the turn and checkpoints its thread ID.
use multicc_core::chat_turn_host::{Outcome, RunResult};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    ffi::OsString,
    fs, io,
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
const EXIT_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_FRAME: u64 = 4 * 1024 * 1024;
const TAIL_BYTES: usize = 8192;
pub(super) const DEFAULT_PROVIDER_ID: &str = "codex-official";
pub(super) const DEFAULT_PROVIDER_NAME: &str = "同 Codex 终端";

pub(super) struct Launch {
    pub app_server: bool,
    pub cwd: PathBuf,
    pub home: PathBuf,
    pub thread: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub proxy: Option<Managed>,
}

pub(super) struct Managed {
    pub home: PathBuf,
    pub endpoint: String,
    pub token: String,
}

pub(super) enum Event {
    Thread(String),
    Frame(Value),
    Frames(Vec<Value>),
}

pub(super) fn binary() -> OsString {
    crate::cli_bin::resolve_codex_bin()
}

pub(super) fn valid_thread(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

pub(super) async fn managed_home(home: &Path, session: &str) -> Result<PathBuf, String> {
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
    super::shell::blocking(move || {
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
        for file in ["auth.json", "config.toml"] {
            match fs::symlink_metadata(home.join(file)) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                Ok(_) => return Err("codex_session_home_contains_provider_configuration".into()),
                Err(error) => return Err(error.to_string()),
            }
        }
        Ok(home)
    })
    .await
}

impl Launch {
    fn spawn(&self) -> io::Result<Child> {
        let mut command = if self.app_server {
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
        } else {
            let mut command = Command::new(binary());
            command.args([
                "exec",
                "--json",
                "--skip-git-repo-check",
                "--dangerously-bypass-approvals-and-sandbox",
            ]);
            if let Some(effort) = &self.effort {
                command
                    .arg("-c")
                    .arg(format!("model_reasoning_effort={}", json!(effort)));
            }
            command
        };
        command
            .current_dir(&self.cwd)
            .env_clear()
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home);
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
        if let Some(model) = &self.model {
            command.arg("--model").arg(model);
        }
        if let Some(proxy) = &self.proxy {
            let flag = if self.app_server { "--config" } else { "-c" };
            for setting in [
                "model_provider=\"multicc_native\"".to_owned(),
                "model_providers.multicc_native.name=\"MultiCC\"".to_owned(),
                format!(
                    "model_providers.multicc_native.base_url={}",
                    json!(proxy.endpoint)
                ),
                "model_providers.multicc_native.wire_api=\"responses\"".to_owned(),
                "model_providers.multicc_native.env_key=\"MULTICC_CODEX_ROUTE_KEY\"".to_owned(),
                "model_providers.multicc_native.requires_openai_auth=false".to_owned(),
                "cli_auth_credentials_store=\"file\"".to_owned(),
            ] {
                command.arg(flag).arg(setting);
            }
            command
                .env("CODEX_HOME", &proxy.home)
                .env("MULTICC_CODEX_ROUTE_KEY", &proxy.token);
            for key in ["NO_PROXY", "no_proxy"] {
                let inherited = std::env::var(key).unwrap_or_default();
                command.env(key, format!("127.0.0.1,{inherited}"));
            }
        }
        if !self.app_server {
            if let Some(thread) = &self.thread {
                command.arg("resume").arg(thread);
            }
            command.arg("-");
        }
        #[cfg(unix)]
        command.process_group(0);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
    }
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

#[cfg(unix)]
fn signal_group(pid: Option<u32>, signal: i32) -> bool {
    let Some(pid) = pid else { return false };
    // The bridge and its app-server share the process group created at spawn.
    unsafe { libc::kill(-(pid as i32), signal) == 0 }
}

async fn stop(child: &mut Child) -> bool {
    #[cfg(unix)]
    let pid = child.id();
    let stopped = match timeout(EXIT_TIMEOUT, child.wait()).await {
        Ok(result) => result.is_ok(),
        Err(_) => {
            #[cfg(unix)]
            signal_group(pid, libc::SIGKILL);
            let _ = child.start_kill();
            timeout(EXIT_TIMEOUT, child.wait())
                .await
                .is_ok_and(|result| result.is_ok())
        }
    };
    #[cfg(unix)]
    if signal_group(pid, 0) {
        signal_group(pid, libc::SIGKILL);
        for _ in 0..30 {
            if !signal_group(pid, 0) {
                return stopped;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        return false;
    }
    stopped
}

pub(super) async fn run<F, Fut>(
    launch: Launch,
    prompt: &str,
    mut cancel: oneshot::Receiver<()>,
    mut emit: F,
) -> RunResult
where
    F: FnMut(Event) -> Fut,
    Fut: std::future::Future<Output = Result<(), String>>,
{
    let mut child = match launch.spawn() {
        Ok(child) => child,
        Err(error) => {
            return RunResult {
                outcome: Outcome::Failed(format!("Codex bridge spawn failed: {error}")),
                writer_stopped: true,
            }
        }
    };
    let input = child.stdin.take().expect("piped stdin");
    let mut output = BufReader::new(child.stdout.take().expect("piped stdout"));
    let mut stderr = tokio::spawn(stderr_tail(child.stderr.take().expect("piped stderr")));
    let app_server = launch.app_server;
    let request = if app_server {
        json!({"text":prompt}).to_string() + "\n"
    } else {
        prompt.to_owned()
    };
    let mut decoder = Decoder::default();
    let mut line = Vec::new();
    let mut resident_input = None;
    let mut outcome = {
        let write = async move {
            let mut input = input;
            input.write_all(request.as_bytes()).await?;
            Ok::<_, io::Error>(app_server.then_some(input))
        };
        tokio::pin!(write);
        let mut sent = false;
        let startup = tokio::time::sleep(START_TIMEOUT);
        tokio::pin!(startup);
        loop {
            let mut frame = (&mut output).take(MAX_FRAME + 1);
            let next = tokio::select! {
                biased;
                _ = &mut cancel => break Outcome::Cancelled,
                _ = &mut startup, if !sent => break Outcome::Failed("Codex app-server startup timed out".into()),
                result = &mut write, if (decoder.ready || !app_server) && !sent => {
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
            let Ok(frame) = frame else {
                break Outcome::Failed("Codex bridge returned an invalid event".into());
            };
            let event = if launch.app_server {
                decoder.decode(frame)
            } else {
                decoder.decode_exec(frame, launch.thread.as_deref())
            };
            match event {
                Ok(Some(event)) => {
                    if let Err(error) = emit(event).await {
                        break Outcome::Failed(error);
                    }
                }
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
                let tail = tail.trim();
                if !tail.is_empty() {
                    error.push('\n');
                    error.push_str(tail);
                }
            }
        }
        Err(_) => stderr.abort(),
        _ => (),
    }
    if !writer_stopped && matches!(outcome, Outcome::Result(_)) {
        outcome = Outcome::Failed("Codex process did not release the native thread".into());
    }
    if let (Some(proxy), Outcome::Failed(error)) = (&launch.proxy, &mut outcome) {
        *error = error.replace(&proxy.token, "[redacted]");
    }
    RunResult {
        outcome,
        writer_stopped,
    }
}

#[derive(Default)]
struct Decoder {
    ready: bool,
    turn_id: Option<String>,
    deltas: HashSet<String>,
    usage: Value,
    error: Option<String>,
}

impl Decoder {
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
            "item/completed" if item["type"] == "commandExecution" => {
                command_result(item, "aggregatedOutput", "exitCode")
            }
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
                    Some("completed") => completion(self.usage.take()),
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
        for (key, count) in [
            ("input_tokens", get("inputTokens").saturating_sub(cached)),
            ("cached_input_tokens", cached),
            ("cache_read_input_tokens", cached),
            ("cache_creation_input_tokens", get("cacheWriteInputTokens")),
            ("output_tokens", get("outputTokens")),
            ("reasoning_output_tokens", get("reasoningOutputTokens")),
        ] {
            let previous = self.usage[key].as_u64().unwrap_or(0);
            self.usage[key] = json!(previous.saturating_add(count));
        }
        if usage["modelContextWindow"].is_number() {
            self.usage["model_context_window"] = usage["modelContextWindow"].clone();
        }
    }

    fn decode_exec(
        &mut self,
        frame: Value,
        expected: Option<&str>,
    ) -> Result<Option<Event>, Outcome> {
        let item = &frame["item"];
        let event = match frame["type"].as_str().unwrap_or("") {
            "thread.started" => {
                let id = frame["thread_id"]
                    .as_str()
                    .filter(|id| valid_thread(id))
                    .ok_or_else(|| {
                        Outcome::Failed("Codex exec returned an invalid thread ID".into())
                    })?;
                if expected.is_some_and(|expected| expected != id) {
                    return Err(Outcome::Failed(
                        "Codex exec opened a different native thread".into(),
                    ));
                }
                self.ready = true;
                return Ok(Some(Event::Thread(id.into())));
            }
            "item.completed" if self.ready && item["type"] == "agent_message" => {
                text_frame(&item["text"])
            }
            "item.started" if self.ready && item["type"] == "command_execution" => {
                command_frame(item)
            }
            "item.completed" if self.ready && item["type"] == "command_execution" => {
                command_result(item, "aggregated_output", "exit_code")
            }
            "item.started" | "item.updated" | "item.completed"
                if self.ready && item["type"] == "todo_list" =>
            {
                let active_next = frame["type"] != "item.completed";
                let Some(steps) = normalize_plan_steps(&item["items"], active_next) else {
                    return Ok(None);
                };
                let id = item["id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("codex_todo_list");
                return Ok(Some(Event::Frames(steps_frames(id, steps, None))));
            }
            "turn/plan/updated" | "turn.plan.updated" if self.ready => {
                let source = frame.get("params").unwrap_or(&frame);
                let Some(steps) = normalize_plan_steps(&source["plan"], false) else {
                    return Ok(None);
                };
                let id = source["turnId"]
                    .as_str()
                    .or_else(|| source["turn_id"].as_str())
                    .filter(|s| !s.is_empty())
                    .map(|t| format!("codex_plan_{t}"))
                    .unwrap_or_else(|| "codex_plan".into());
                return Ok(Some(Event::Frames(steps_frames(
                    &id,
                    steps,
                    source["explanation"].as_str(),
                ))));
            }
            "turn.completed" if self.ready => {
                let usage = &frame["usage"];
                let cached = usage["cached_input_tokens"].as_u64().unwrap_or(0);
                let input = usage["input_tokens"]
                    .as_u64()
                    .unwrap_or(0)
                    .saturating_sub(cached);
                let mut usage = usage.as_object().cloned().unwrap_or_default();
                usage.insert("input_tokens".into(), json!(input));
                usage.insert("cache_read_input_tokens".into(), json!(cached));
                return Err(completion(Value::Object(usage)));
            }
            "turn.failed" | "error" => {
                let message = frame["error"]["message"]
                    .as_str()
                    .or_else(|| frame["message"].as_str())
                    .map(String::from);
                if frame["type"] == "turn.failed" {
                    return Err(Outcome::Failed(
                        message
                            .or_else(|| self.error.take())
                            .unwrap_or_else(|| "Codex exec turn failed".into()),
                    ));
                }
                self.error = message;
                return Ok(None);
            }
            _ => return Ok(None),
        };
        Ok(Some(Event::Frame(event)))
    }
}

fn text_frame(text: &Value) -> Value {
    json!({"type":"assistant","message":{"content":[{"type":"text","text":text}]}})
}

fn completion(mut usage: Value) -> Outcome {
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
    fn exec_todo_list_translates_active_and_completed_steps() {
        let mut decoder = Decoder::default();
        let _ = decoder
            .decode_exec(json!({"type":"thread.started","thread_id":"th_exec"}), None)
            .ok()
            .expect("thread.started ok");
        let updated = decoder
            .decode_exec(
                json!({
                    "type": "item.updated",
                    "item": {
                        "id": "todo_1",
                        "type": "todo_list",
                        "items": [
                            { "text": "读取配置", "completed": true },
                            { "text": "修复问题", "completed": false },
                            { "text": "回归验证", "completed": false }
                        ]
                    }
                }),
                None,
            )
            .ok()
            .expect("item.updated ok")
            .expect("expected todo_list frames");
        let Event::Frames(frames) = updated else {
            panic!("expected Event::Frames");
        };
        assert_eq!(
            frames[0]["message"]["content"][0]["input"]["steps"],
            json!([
                { "title": "读取配置", "status": "done" },
                { "title": "修复问题", "status": "in_progress" },
                { "title": "回归验证", "status": "pending" }
            ])
        );
    }
}

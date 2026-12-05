//! Claude turn execution shared by the gateway and the stream protocol kernel.
//! A turn holds its process lease through exit. The caller owns the durable
//! user message and must finish the transcript before publishing completion.
use std::collections::HashSet;
use std::future::Future;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{timeout, Instant};

use crate::background_hold::{Hold, DEFAULT_MAX_MS, QUIET_MS};
use crate::claude_process::{ClaudeProcess, Event, StartInput};
use crate::exact_secret::{normalize_secrets, redact_fragments, Secrets};
use crate::js::JsString;

const STOP_GRACE: Duration = Duration::from_secs(5);
const PULSE_TIMEOUT: Duration = Duration::from_secs(600);
const MAX_PENDING_EVENTS: usize = 128;

/// Live tasks reported by this process. Old notification replays do not start
/// work; only an explicit start (or async tool receipt) can add an owner.
#[derive(Default)]
struct BackgroundTasks {
    active: HashSet<String>,
    ended: HashSet<String>,
}

impl BackgroundTasks {
    fn observe(&mut self, event: &Value) {
        if event["type"] == "system" {
            let id = event["task_id"].as_str().filter(|id| !id.is_empty());
            match event["subtype"].as_str() {
                Some("task_started") => {
                    if let Some(id) = id {
                        self.ended.remove(id);
                        self.active.insert(id.to_owned());
                    }
                }
                Some("task_notification") => {
                    if let Some(id) = id {
                        self.active.remove(id);
                        self.ended.insert(id.to_owned());
                    }
                }
                _ => {}
            }
        }
        // The Agent tool can return an async receipt even when the start
        // notification is delayed. SendMessage may also revive an old agent.
        let result = event
            .get("tool_use_result")
            .or_else(|| event.get("toolUseResult"));
        if let Some(result) = result {
            let async_start = result["isAsync"] == true && result["status"] == "async_launched";
            let resumed = result["success"] == true && result["resumedAgentId"].is_string();
            if async_start || resumed {
                let id = result["agentId"]
                    .as_str()
                    .or_else(|| result["resumedAgentId"].as_str());
                if let Some(id) = id.filter(|id| !id.is_empty()) {
                    if resumed {
                        self.ended.remove(id);
                    }
                    if !self.ended.contains(id) {
                        self.active.insert(id.to_owned());
                    }
                }
            }
        }
    }

    fn active(&self) -> bool {
        !self.active.is_empty()
    }
}

#[derive(Clone)]
pub enum Outcome {
    Result(Value),
    WaitingForUser,
    Cancelled,
    Failed(String),
}

pub struct RunResult {
    pub outcome: Outcome,
    pub writer_stopped: bool,
}

/// The process and its event stream belong to a session, not to a single
/// request. Callers must serialize turns and retain the route and writer lease
/// for the full process lifetime. A cancelled/failed lane must be closed.
pub struct ResidentClaude {
    process: ClaudeProcess,
    events: mpsc::Receiver<Event>,
    saturated: watch::Receiver<bool>,
    secrets: Secrets,
    secret_values: Vec<JsString>,
    session_id: String,
    reusable: bool,
}

impl ResidentClaude {
    pub async fn start<Started, StartFuture>(
        options: StartInput,
        started: Started,
    ) -> Result<Self, RunResult>
    where
        Started: FnOnce(i32) -> StartFuture,
        StartFuture: Future<Output = Result<(), String>>,
    {
        let session_id = options.launch.session_id.clone();
        let secret_values: Vec<_> = [
            "ANTHROPIC_AUTH_TOKEN",
            "ANTHROPIC_API_KEY",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "MULTICC_ROUTER_CAPABILITY",
        ]
        .into_iter()
        .filter_map(|key| {
            options
                .launch
                .env
                .get(key)?
                .as_str()
                .map(JsString::from_rust_str)
        })
        .collect();
        let secrets = normalize_secrets(secret_values.iter().cloned());
        let (send, mut events) = mpsc::channel(MAX_PENDING_EVENTS);
        let (overflow, saturated) = watch::channel(false);
        let process = ClaudeProcess::new(move |event| {
            if let Err(mpsc::error::TrySendError::Full(_)) = send.try_send(event) {
                overflow.send_replace(true);
            }
        });
        if let Err(error) = process.start_native_bound(options, started).await {
            let detail = with_stderr(error.to_string(), &process.stderr_tail(), &secrets);
            stop(&process, &mut events, false).await;
            let writer_stopped = !process.alive()
                && crate::writer_group::stop_owned(process.pid().max(0) as u32).await;
            return Err(RunResult {
                outcome: Outcome::Failed(detail),
                writer_stopped,
            });
        }
        Ok(Self {
            process,
            events,
            saturated,
            secrets,
            secret_values,
            session_id,
            reusable: true,
        })
    }

    pub fn pid(&self) -> i32 {
        self.process.pid()
    }
    pub fn alive(&self) -> bool {
        self.process.alive()
    }

    pub fn reusable(&self) -> bool {
        self.reusable && self.process.alive()
    }

    pub async fn set_model(&mut self, model: Option<String>) -> Result<(), String> {
        if !self.reusable() {
            return Err("Claude resident process must be recycled".into());
        }
        if self.process.set_model(model).await.is_err() {
            self.reusable = false;
            return Err("Claude model update failed; process must be recycled".into());
        }
        Ok(())
    }

    /// Replace per-turn MCP credentials before admitting another turn. An
    /// uncertain control result makes this process unsafe to reuse.
    pub async fn set_mcp_servers(&mut self, servers: Value) -> Result<(), String> {
        if !self.reusable() {
            return Err("Claude resident process must be recycled".into());
        }
        if let Some(configs) = servers.as_object() {
            for env in configs
                .values()
                .filter_map(|config| config.get("env").and_then(Value::as_object))
            {
                for (key, value) in env {
                    let key = key.to_ascii_uppercase();
                    if ["TOKEN", "SECRET", "PASSWORD", "API_KEY", "CAPABILITY"]
                        .iter()
                        .any(|part| key.contains(part))
                    {
                        if let Some(value) = value.as_str().filter(|value| !value.is_empty()) {
                            let value = JsString::from_rust_str(value);
                            if !self.secret_values.contains(&value) {
                                self.secret_values.push(value);
                            }
                        }
                    }
                }
            }
            for headers in configs
                .values()
                .filter_map(|config| config.get("headers").and_then(Value::as_object))
            {
                for (key, value) in headers {
                    if key.eq_ignore_ascii_case("authorization") {
                        if let Some(value) = value.as_str().filter(|value| !value.is_empty()) {
                            for secret in [Some(value), value.strip_prefix("Bearer ")]
                                .into_iter()
                                .flatten()
                                .filter(|value| !value.is_empty())
                            {
                                let secret = JsString::from_rust_str(secret);
                                if !self.secret_values.contains(&secret) {
                                    self.secret_values.push(secret);
                                }
                            }
                        }
                    }
                }
            }
            self.secrets = normalize_secrets(self.secret_values.iter().cloned());
        }
        if self.process.set_mcp_servers(servers).await.is_err() {
            self.reusable = false;
            return Err("Claude MCP server update failed; process must be recycled".into());
        }
        Ok(())
    }

    pub async fn turn<F, Fut>(
        &mut self,
        text: &str,
        user_uuid: &str,
        cancel: oneshot::Receiver<()>,
        emit: F,
    ) -> Outcome
    where
        F: FnMut(Value) -> Fut,
        Fut: Future<Output = ()>,
    {
        if !self.reusable() {
            return Outcome::Failed("Claude resident process must be recycled".into());
        }
        self.reusable = false;
        let outcome = self.process_turn(text, user_uuid, cancel, emit).await;
        self.reusable = matches!(&outcome, Outcome::Result(event) if completed_result(event))
            && self.process.alive();
        outcome
    }

    async fn process_turn<F, Fut>(
        &mut self,
        text: &str,
        user_uuid: &str,
        mut cancel: oneshot::Receiver<()>,
        mut emit: F,
    ) -> Outcome
    where
        F: FnMut(Value) -> Fut,
        Fut: Future<Output = ()>,
    {
        if !matches!(cancel.try_recv(), Err(oneshot::error::TryRecvError::Empty)) {
            return Outcome::Cancelled;
        }
        let prompt = json!({"type":"user","session_id":self.session_id,"uuid":user_uuid,
        "parent_tool_use_id":null,"message":{"role":"user","content":[{"type":"text","text":text}]}});
        let process = &self.process;
        let events = &mut self.events;
        let saturated = &mut self.saturated;
        let secrets = &self.secrets;
        let sent = tokio::select! {
            biased;
            _ = &mut cancel => {
                return Outcome::Cancelled;
            }
            result = process.send_user(prompt.to_string()) => result,
        };
        if let Err(error) = sent {
            let detail = with_stderr(error.to_string(), &process.stderr_tail(), secrets);
            return Outcome::Failed(detail);
        }
        let mut background = BackgroundTasks::default();
        let mut hold = Hold::new(QUIET_MS, DEFAULT_MAX_MS);
        let started_at = Instant::now();
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        loop {
            tokio::select! {
                biased;
                _ = &mut cancel => break Outcome::Cancelled,
                _ = saturated.changed() => break Outcome::Failed("Claude process output exceeded the turn event queue".into()),
                _ = tick.tick(), if hold.is_held() => {
                    if let Some(mut release) = hold.tick(started_at.elapsed().as_millis() as f64, background.active()) {
                        // The accounting path consumes `usage`; the hold sums
                        // per-query usage separately from the last wake result.
                        if let Some(usage) = release.event.get("held_usage").cloned() {
                            release.event["usage"] = usage;
                        }
                        break result_outcome(release.event);
                    }
                },
                event = timeout(PULSE_TIMEOUT, events.recv()) => match event {
                    Ok(Some(Event::Message(line))) => match decode_event(&line, secrets) {
                        Ok(event) => {
                            background.observe(&event);
                            if hold.is_held() && hold.observe(&event) { continue; }
                            if is_turn_result(&event) {
                                if hold.start(&event, true, background.active()) { continue; }
                                break result_outcome(event);
                            }
                            emit(event).await;
                        },
                        Err(error) => break Outcome::Failed(format!("invalid Claude event: {error}")),
                    },
                    Ok(Some(Event::Error(error))) => {
                        break Outcome::Failed(with_stderr(error, &process.stderr_tail(), secrets));
                    }
                    Ok(Some(Event::Exit { code, signal, stderr_tail })) => {
                        break Outcome::Failed(with_stderr(
                            format!("Claude process exited before the result (code {code:?}, signal {signal:?})"),
                            &stderr_tail,
                            secrets,
                        ));
                    }
                    Ok(Some(Event::HookCallback { request_id, .. })) => {
                        // This host did not register a hook and cannot answer a
                        // provider-controlled callback as though it had run.
                        let _ = process.respond_control_error(request_id, "hook is not registered".into());
                    }
                    Ok(Some(Event::ControlCancel { .. })) => {}
                    Ok(None) => break Outcome::Failed("Claude process event stream closed".into()),
                    Err(_) => break Outcome::Failed("Claude process produced no events before the idle deadline".into()),
                }
            }
        }
    }

    pub async fn close(&mut self, interrupt: bool) -> bool {
        self.reusable = false;
        stop(&self.process, &mut self.events, interrupt).await;
        !self.process.alive()
            && crate::writer_group::stop_owned(self.process.pid().max(0) as u32).await
    }
}

/// Single-turn compatibility owner. The gateway must retain ResidentClaude
/// at session scope before this wrapper can be replaced by cross-turn reuse.
pub async fn run<F, Fut, Started, StartFuture>(
    options: StartInput,
    text: &str,
    user_uuid: &str,
    mut cancel: oneshot::Receiver<()>,
    emit: F,
    started: Started,
) -> RunResult
where
    F: FnMut(Value) -> Fut,
    Fut: Future<Output = ()>,
    Started: FnOnce(i32) -> StartFuture,
    StartFuture: Future<Output = Result<(), String>>,
{
    if !matches!(cancel.try_recv(), Err(oneshot::error::TryRecvError::Empty)) {
        return RunResult {
            outcome: Outcome::Cancelled,
            writer_stopped: true,
        };
    }
    let mut resident = match ResidentClaude::start(options, started).await {
        Ok(resident) => resident,
        Err(error) => return error,
    };
    let outcome = resident.turn(text, user_uuid, cancel, emit).await;
    let writer_stopped = resident.close(matches!(outcome, Outcome::Cancelled)).await;
    RunResult {
        outcome,
        writer_stopped,
    }
}

pub fn is_turn_result(event: &Value) -> bool {
    event["type"] == "result"
        && event["parent_tool_use_id"].is_null()
        && event["origin"]["kind"] != "task-notification"
}

pub fn result_outcome(event: Value) -> Outcome {
    if matches!(
        event["terminal_reason"].as_str(),
        Some("cancelled" | "aborted" | "interrupted")
    ) {
        Outcome::Cancelled
    } else {
        Outcome::Result(event)
    }
}

pub fn completed_result(event: &Value) -> bool {
    event["subtype"] == "success"
        && event["is_error"] == false
        && (event.get("terminal_reason").is_none() || event["terminal_reason"] == "completed")
}

fn decode_event(line: &str, secrets: &Secrets) -> Result<Value, String> {
    let safe = crate::provider_scrub_json::scrub_json(line, secrets)?;
    let mut event = serde_json::from_str::<Value>(&safe).map_err(|error| error.to_string())?;
    // The shared semantic scrubber handles assistant/user text but does not
    // visit the CLI's terminal result field, which is also user-visible.
    if event["type"] == "result" {
        if let Some(result) = event["result"].as_str() {
            let redacted = redact_fragments(vec![JsString::from_rust_str(result)], secrets);
            if let Some(result) = redacted.first() {
                event["result"] = Value::String(result.to_string_lossy());
            }
        }
    }
    Ok(event)
}

async fn stop(process: &ClaudeProcess, events: &mut mpsc::Receiver<Event>, interrupt: bool) {
    // Await the interrupt acknowledgement while draining output. Closing the
    // input afterwards gives the CLI time to flush its native transcript.
    if interrupt && process.alive() {
        let _ = timeout(Duration::from_secs(2), process.interrupt()).await;
    }
    process.close_input();
    if wait_for_exit(process, events).await {
        return;
    }
    process.kill(Some("SIGKILL".into()));
    let _ = wait_for_exit(process, events).await;
}

async fn wait_for_exit(process: &ClaudeProcess, events: &mut mpsc::Receiver<Event>) -> bool {
    let deadline = Instant::now() + STOP_GRACE;
    loop {
        if !process.alive() {
            return true;
        }
        match tokio::time::timeout_at(deadline, events.recv()).await {
            Ok(Some(Event::Exit { .. })) => return true,
            Ok(Some(_)) => {}
            _ => return !process.alive(),
        }
    }
}

fn with_stderr(mut message: String, tail: &str, secrets: &Secrets) -> String {
    let tail = tail.trim();
    if !tail.is_empty() {
        message.push('\n');
        message.push_str(tail);
    }
    let safe = redact_fragments(vec![JsString::from_rust_str(&message)], secrets);
    safe.first()
        .map_or_else(String::new, JsString::to_string_lossy)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn tracks_concurrent_agents_and_ignores_replayed_completions() {
        let mut tasks = BackgroundTasks::default();
        tasks.observe(&json!({"type":"system","subtype":"task_notification","task_id":"old"}));
        assert!(!tasks.active());
        tasks.observe(&json!({"type":"system","subtype":"task_started","task_id":"a"}));
        tasks.observe(&json!({"type":"user","tool_use_result":{"isAsync":true,"status":"async_launched","agentId":"b"}}));
        tasks.observe(&json!({"type":"system","subtype":"task_notification","task_id":"a"}));
        assert!(tasks.active());
        tasks.observe(&json!({"type":"system","subtype":"task_notification","task_id":"b"}));
        assert!(!tasks.active());
        // A late receipt cannot resurrect a completed run.
        tasks.observe(&json!({"type":"user","tool_use_result":{"isAsync":true,"status":"async_launched","agentId":"b"}}));
        assert!(!tasks.active());
        tasks.observe(
            &json!({"type":"user","tool_use_result":{"success":true,"resumedAgentId":"a"}}),
        );
        assert!(tasks.active());
        tasks.observe(&json!({"type":"system","subtype":"task_notification","task_id":"a"}));
        assert!(!tasks.active());
    }

    fn fake_options() -> StartInput {
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/helpers/fake-claude-lane.js");
        let mut launch = crate::claude_lane::LaunchInput {
            session_id: "00000000-0000-4000-8000-000000000001".into(),
            ..Default::default()
        };
        launch.env.insert(
            "PATH".into(),
            json!(std::env::var("PATH").unwrap_or_default()),
        );
        StartInput {
            binary: "node".into(),
            binary_args: vec![fixture.to_string_lossy().into_owned()],
            launch,
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn resident_process_handles_two_turns_without_a_restart() {
        let mut options = fake_options();
        options
            .launch
            .env
            .insert("FAKE_CLAUDE_SCENARIO".into(), json!("held-attributed"));
        let mut lane = match ResidentClaude::start(options, |_| async { Ok(()) }).await {
            Ok(lane) => lane,
            Err(_) => panic!("resident start failed"),
        };
        let pid = lane.pid();
        for (prompt, uuid) in [("one", "u1"), ("two", "u2")] {
            lane.set_model(Some(format!("model-{uuid}"))).await.unwrap();
            lane.set_mcp_servers(
                json!({"multicc_router":{"command":"router","env":{"TOKEN":uuid}}}),
            )
            .await
            .unwrap();
            let (_tx, rx) = oneshot::channel();
            let outcome = timeout(
                Duration::from_secs(10),
                lane.turn(prompt, uuid, rx, |_| async {}),
            )
            .await
            .expect("turn timeout");
            match outcome {
                Outcome::Result(event) => assert_eq!(event["result"], format!("echo:{prompt}")),
                _ => panic!("turn failed"),
            }
            assert!(lane.alive());
            assert_eq!(lane.pid(), pid);
        }
        assert!(lane.close(false).await);
    }

    #[tokio::test]
    async fn failed_mcp_rebind_disables_reuse() {
        let mut lane = match ResidentClaude::start(fake_options(), |_| async { Ok(()) }).await {
            Ok(lane) => lane,
            Err(_) => panic!("resident start failed"),
        };
        assert!(lane.set_mcp_servers(json!({"bad":{}})).await.is_err());
        assert!(!lane.reusable());
        assert!(lane.close(false).await);
    }

    #[tokio::test]
    async fn refreshed_mcp_secrets_are_redacted_from_output() {
        let mut options = fake_options();
        options
            .launch
            .env
            .insert("FAKE_CLAUDE_SCENARIO".into(), json!("held-attributed"));
        let mut lane = match ResidentClaude::start(options, |_| async { Ok(()) }).await {
            Ok(lane) => lane,
            Err(_) => panic!("resident start failed"),
        };
        lane.set_mcp_servers(
            json!({"router":{"env":{"MULTICC_ROUTER_CAPABILITY":"a-private-token"}}}),
        )
        .await
        .unwrap();
        let (_tx, rx) = oneshot::channel();
        let outcome = lane.turn("a-private-token", "u1", rx, |_| async {}).await;
        match outcome {
            Outcome::Result(event) => {
                assert!(!event.to_string().contains("a-private-token"));
                assert!(event["result"].as_str().unwrap().contains("REDACTED"));
            }
            _ => panic!("turn failed"),
        }
        assert!(lane.close(false).await);
    }

    #[tokio::test]
    async fn cancelled_resident_cannot_be_reused() {
        let mut lane = match ResidentClaude::start(fake_options(), |_| async { Ok(()) }).await {
            Ok(lane) => lane,
            Err(_) => panic!("resident start failed"),
        };
        let (tx, rx) = oneshot::channel();
        tx.send(()).unwrap();
        assert!(matches!(
            lane.turn("ignored", "u1", rx, |_| async {}).await,
            Outcome::Cancelled
        ));
        assert!(!lane.reusable());
        let (_tx, rx) = oneshot::channel();
        assert!(matches!(
            lane.turn("must not run", "u2", rx, |_| async {}).await,
            Outcome::Failed(_)
        ));
        assert!(lane.close(false).await);
    }

    #[tokio::test]
    async fn live_process_waits_for_background_wake_and_uses_final_answer() {
        let options = fake_options();
        let (_cancel_tx, cancel_rx) = oneshot::channel();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        let result = timeout(
            Duration::from_secs(15),
            run(
                options,
                "EVT_NATIVE_HOLD",
                "u1",
                cancel_rx,
                move |event| {
                    sink.lock().unwrap().push(event);
                    std::future::ready(())
                },
                |_| async { Ok(()) },
            ),
        )
        .await
        .expect("held turn finished");
        match result.outcome {
            Outcome::Result(event) => {
                assert_eq!(event["result"], "final answer");
                assert_eq!(event["usage"]["input_tokens"], 10.0);
            }
            _ => panic!("expected completed result"),
        }
        assert!(result.writer_stopped);
        assert!(seen
            .lock()
            .unwrap()
            .iter()
            .any(|e| e["subtype"] == "task_notification"));
    }

    #[tokio::test]
    async fn cancel_stops_a_held_process_and_does_not_report_success() {
        let (cancel_tx, cancel_rx) = oneshot::channel();
        let (started_tx, mut started_rx) = mpsc::unbounded_channel();
        let task = tokio::spawn(run(
            fake_options(),
            "EVT_NATIVE_HOLD_PENDING",
            "u2",
            cancel_rx,
            move |event| {
                if event["subtype"] == "task_started" {
                    let _ = started_tx.send(());
                }
                std::future::ready(())
            },
            |_| async { Ok(()) },
        ));
        timeout(Duration::from_secs(10), started_rx.recv())
            .await
            .expect("task started")
            .expect("event");
        cancel_tx.send(()).expect("cancel sent");
        let result = timeout(Duration::from_secs(10), task)
            .await
            .expect("cancel settled")
            .unwrap();
        assert!(matches!(result.outcome, Outcome::Cancelled));
        assert!(result.writer_stopped);
    }
}

//! Rust-only host for the production chat WebSocket. A session's lock orders
//! durable transcript writes, replay snapshots and live fan-out. Provider IO
//! runs outside this lock, and connection loss does not abandon a turn.
mod air;
mod auth;
mod claude_resident;
mod cli_handoff;
mod cli_runner;
mod codex;
pub(crate) use cli_handoff::switch_cli;
pub(crate) mod first_tasks;
pub(crate) mod frames;
pub(crate) mod history;
mod im;
mod launch;
#[path = "app/session_routes/native_state.rs"]
pub(crate) mod lifecycle;
pub(crate) mod orchestration;
mod prompt_assembly;
pub(crate) mod provider;
mod question;
pub(crate) mod question_delivery;
mod route;
pub(crate) mod session_list;
mod shell;
mod shell_http;
mod store;
mod turn_runtime;
mod usage;

pub use auth::ConnectionRequest;
pub(crate) use im::{im_admit, im_record, im_wait};
pub(crate) use store::{lookup as find_session_record, records as session_records};

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, Mutex as SyncMutex, OnceLock, Weak,
};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use hyper::body::Bytes;
use multicc_core::{
    api_contract, auth_runtime, chat_turn_host, chat_ws_control,
    js::{self, JsString, JsValue as V},
    quota_guard, random_id, ws_admission,
};
use serde_json::{json, Value};
use tokio::sync::{oneshot, Mutex, OnceCell, OwnedMutexGuard};
use tokio_tungstenite::{
    tungstenite::{
        error::{CapacityError, Error as WsError},
        protocol::{frame::coding::CloseCode, CloseFrame},
        Message,
    },
    WebSocketStream,
};

use crate::{
    app::{air_routes::native::workspace as air_workspace, App},
    ws_chat_hub::ChatHub,
    ws_registry::Frame,
};
use store::{optional_text, Stored};

const SEND_TIMEOUT: Duration = Duration::from_secs(5);
const CLOSE_GRACE: Duration = Duration::from_secs(30);
const QUEUE_CAPACITY: usize = 512;
const QUEUE_BYTES: usize = 8 * 1024 * 1024;
const MAX_OUTPUT_BYTES: usize = 4 * 1024 * 1024;
const HISTORY_PAGE: usize = 5;

type SessionCell = Arc<OnceCell<Arc<Mutex<Session>>>>;

#[derive(Default)]
pub struct Host {
    activity_cache: session_list::HistoryTimes,
    hub: Arc<ChatHub>,
    sessions: Mutex<HashMap<String, SessionCell>>,
    lifecycle_locks: SyncMutex<HashMap<String, Weak<Mutex<()>>>>,
    // Orders cache publication with writes. Acquire after the live session
    // mutex when both are needed. Record tables themselves belong to App.
    pub(crate) records: Arc<Mutex<()>>,
    history_order: Mutex<()>,
    usage_lock: Mutex<()>,
    role_snapshots: Mutex<HashMap<String, Value>>,
    epoch: OnceLock<String>,
    route_generation: AtomicU64,
    draining: AtomicBool,
}

struct Session {
    stored: Stored,
    native_started: bool,
    active: Option<Active>,
    shell_worker: bool,
    last_activity: Option<u64>,
    lifecycle_busy: Arc<AtomicBool>,
    resident_claude: Option<ClaudeResident>,
}

struct ClaudeResident {
    lane: chat_turn_host::ResidentClaude,
    #[allow(dead_code)]
    // kept: not reachable from the Rust front door yet; wiring lands with the remaining no-node batches
    proxy: Option<provider::Proxy>,
    writer: Option<shell::Writer>,
    guard_turn: String,
    birth: String,
    contract: String,
    last_end: Option<TurnEnd>,
}

/// Close the idle session process before workspace maintenance, route change,
/// or eviction. Its first turn's inherited guard survives across every turn.
async fn retire_claude_resident(app: &App, id: &str, state: &mut Session) -> Result<(), String> {
    let Some(mut resident) = state.resident_claude.take() else {
        return Ok(());
    };
    let pid = resident.lane.pid();
    let result = async {
        if !resident.lane.close(false).await {
            return Err("resident process exit unverified".into());
        }
        let path =
            multicc_core::writer_group::ChatWriter::path(&app.data_root, &resident.guard_turn)
                .map_err(|error| error.to_string())?;
        if shell::blocking(move || {
            multicc_core::writer_group::ChatWriter::held(&path).map_err(|error| error.to_string())
        })
        .await?
        {
            return Err("resident writer guard is still held".into());
        }
        if let Some(writer) = &resident.writer {
            writer.stop(true, resident.last_end.as_ref()).await?;
        }
        turn_runtime::transition(
            app,
            id,
            &state.stored.record,
            json!({
                "action":"confirmResidentWriterExit","pid":pid,"birth":resident.birth,
                "guardTurnId":resident.guard_turn
            }),
        )
        .await?;
        turn_runtime::remove_guard(app, &resident.guard_turn).await;
        Ok(())
    }
    .await;
    if result.is_err() {
        state.resident_claude = Some(resident);
    }
    result
}

fn schedule_claude_resident_reap(
    app: &Arc<App>,
    id: &str,
    session: &Arc<Mutex<Session>>,
    turn: &str,
) {
    let (app, id, session, turn) = (
        Arc::clone(app),
        id.to_owned(),
        Arc::downgrade(session),
        turn.to_owned(),
    );
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(600)).await;
        let Some(session) = session.upgrade() else {
            return;
        };
        let _lifecycle = app.native_chat.lock_lifecycle(&id).await;
        let mut state = session.lock().await;
        let same = state
            .resident_claude
            .as_ref()
            .and_then(|resident| resident.last_end.as_ref())
            .is_some_and(|last| last.id == turn);
        if same && state.active.is_none() && !state.shell_worker {
            if let Err(error) = retire_claude_resident(&app, &id, &mut state).await {
                eprintln!("[multicc-gateway] resident idle cleanup ({id}): {error}");
            }
        }
    });
}

#[derive(Default)]
pub(crate) struct SessionRuntime {
    pub(crate) active_turn_id: Option<String>,
    pub(crate) shell_worker: bool,
    pub(crate) clients: usize,
    pub(crate) last_activity: Option<u64>,
    pub(crate) resident_alive: bool,
}

impl SessionRuntime {
    pub(crate) fn busy(&self) -> bool {
        self.active_turn_id.is_some() || self.shell_worker
    }
}

#[derive(Clone, Copy)]
struct ShellRoute<'a> {
    required: bool,
    id: Option<&'a str>,
}

struct UnverifiedRecovery {
    outcome: chat_turn_host::Outcome,
    prior_guard: Option<String>,
    attempt_id: String,
    shell: Option<(shell::Writer, shell::Delivery)>,
}

struct Active {
    id: String,
    task: Option<String>,
    delivery: Option<String>,
    route: route::Route,
    start: Instant,
    cancel: Option<oneshot::Sender<()>>,
    cancel_source: Option<&'static str>,
    router_lease: Option<crate::router_tools::Lease>,
    remote_progress: Option<crate::app::cross_machine_dispatch::RemoteProgress>,
    content: String,
    delta: String,
    tools: Vec<Value>,
    tools_bytes: usize,
    observed_roles: usage::ObservedRoles,
    pending_ledger: Option<multicc_core::prompt_ledger::PendingLedgerUpdate>,
    error: Option<String>,
    timeline: Option<multicc_core::turn_progress::timeline::Timeline>,
    live_trace: multicc_core::turn_progress::live_trace::LiveTrace,
    unverified_stop: bool,
    unverified_recovery: Option<UnverifiedRecovery>,
}

impl Active {
    fn take_cancel(&mut self) -> Option<oneshot::Sender<()>> {
        self.take_cancel_for("manual_cancel")
    }

    fn take_cancel_for(&mut self, source: &'static str) -> Option<oneshot::Sender<()>> {
        drop(self.router_lease.take());
        let cancel = self.cancel.take()?;
        self.cancel_source = Some(source);
        Some(cancel)
    }
}

impl Host {
    pub(crate) async fn role_usage_snapshot(&self, id: &str) -> Option<Value> {
        self.role_snapshots.lock().await.get(id).cloned()
    }

    /// Snapshot the active (or specified historical) turn's execution trace
    /// for the on-demand "explain in plain language" endpoint.
    pub(crate) async fn explain_progress_context(
        &self,
        id: &str,
        message_id: Option<&str>,
    ) -> Option<Value> {
        let session = self.loaded(id).await?;
        let state = session.lock().await;
        let cli = store::cli(&state.stored.record);
        let latest_user_before = |end_idx: usize| -> String {
            state.stored.messages[..end_idx]
                .iter()
                .rev()
                .find(|row| {
                    is_role(row, "user")
                        && !store::text(row, "content").trim_start().starts_with('🔇')
                })
                .map(|row| store::text(row, "content"))
                .unwrap_or_default()
        };

        let target_id = message_id.map(str::trim).filter(|s| !s.is_empty());
        if target_id.is_none() {
            if let Some(active) = state.active.as_ref() {
                let mut ctx = active.live_trace.explain_context();
                ctx["cli"] = json!(cli);
                ctx["isStreaming"] = json!(true);
                ctx["userPrompt"] = json!(latest_user_before(state.stored.messages.len()));
                if !active.content.is_empty() || !active.delta.is_empty() {
                    let preview: String = format!("{}{}", active.content, active.delta)
                        .chars()
                        .take(400)
                        .collect();
                    ctx["replyPreview"] = json!(preview);
                }
                return Some(ctx);
            }
        }

        let found_idx = if let Some(mid) = target_id {
            state
                .stored
                .messages
                .iter()
                .rposition(|row| store::optional_text(row, "id").as_deref() == Some(mid))
        } else {
            state
                .stored
                .messages
                .iter()
                .rposition(|row| is_role(row, "assistant"))
        };
        let idx = found_idx?;
        let row = &state.stored.messages[idx];
        let tools_val = row
            .get("tools")
            .map(js::to_serde)
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default();
        let content = store::text(row, "content");
        let mut ctx = multicc_core::turn_progress::live_trace::explain_context_from_history_tools(
            &tools_val, &content,
        );
        ctx["cli"] = json!(cli);
        ctx["isStreaming"] = json!(false);
        ctx["userPrompt"] = json!(latest_user_before(idx));
        Some(ctx)
    }

    /// Snapshot a loaded session without starting a new worker for a file browse.
    pub(crate) async fn active_cwd(&self, id: &str) -> Option<PathBuf> {
        let session = self.loaded(id).await?;
        let state = session.lock().await;
        (state.stored.record != V::Null).then(|| state.stored.cwd.clone())
    }

    pub(crate) async fn active_turns(&self) -> usize {
        let sessions: Vec<_> = self
            .sessions
            .lock()
            .await
            .values()
            .filter_map(|cell| cell.get().cloned())
            .collect();
        let mut active = 0;
        for session in sessions {
            active += usize::from(session.lock().await.active.is_some());
        }
        active
    }

    pub(crate) async fn active_session_ids(&self) -> std::collections::HashSet<String> {
        let cells: Vec<(String, Arc<Mutex<Session>>)> = self
            .sessions
            .lock()
            .await
            .iter()
            .filter_map(|(id, cell)| cell.get().cloned().map(|s| (id.clone(), s)))
            .collect();
        let mut active = std::collections::HashSet::new();
        for (id, session) in cells {
            let state = session.lock().await;
            if state.active.is_some() || state.shell_worker {
                active.insert(id);
            }
        }
        active
    }

    pub(crate) async fn drain(&self, app: &App) -> bool {
        self.draining.store(true, Ordering::Release);
        let mut had_unverified = false;
        let drained = tokio::time::timeout(Duration::from_secs(25), async {
            loop {
                let sessions: Vec<_> = self
                    .sessions
                    .lock()
                    .await
                    .values()
                    .filter_map(|cell| cell.get().cloned())
                    .collect();
                let mut busy = false;
                for session in sessions {
                    let mut state = session.lock().await;
                    if state
                        .active
                        .as_ref()
                        .is_some_and(|turn| turn.unverified_stop)
                    {
                        had_unverified = true;
                        busy |= state.shell_worker;
                        continue;
                    }
                    busy |= state.active.is_some() || state.shell_worker;
                    if let Some(cancel) = state
                        .active
                        .as_mut()
                        .and_then(|turn| turn.take_cancel_for("shutdown"))
                    {
                        let _ = cancel.send(());
                    }
                }
                if !busy {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .is_ok();
        if drained {
            let sessions: Vec<_> = self
                .sessions
                .lock()
                .await
                .iter()
                .filter_map(|(id, cell)| cell.get().cloned().map(|state| (id.clone(), state)))
                .collect();
            for (id, session) in sessions {
                let mut state = session.lock().await;
                if retire_claude_resident(app, &id, &mut state).await.is_err() {
                    had_unverified = true;
                }
            }
        }
        drained && !had_unverified
    }

    /// Serialize admission with maintenance, including for ids that have
    /// never been restored. Maintenance holds this guard through its writes
    /// and workspace operations, then updates or invalidates the cache.
    pub(crate) async fn lock_lifecycle(&self, id: &str) -> OwnedMutexGuard<()> {
        let lock = {
            let mut locks = self
                .lifecycle_locks
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(lock) = locks.get(id).and_then(Weak::upgrade) {
                lock
            } else {
                locks.retain(|_, lock| lock.strong_count() > 0);
                let lock = Arc::new(Mutex::new(()));
                locks.insert(id.to_owned(), Arc::downgrade(&lock));
                lock
            }
        };
        lock.lock_owned().await
    }

    async fn loaded(&self, id: &str) -> Option<Arc<Mutex<Session>>> {
        self.sessions.lock().await.get(id)?.get().cloned()
    }

    pub(crate) async fn runtime(&self, id: &str) -> SessionRuntime {
        let mut runtime = SessionRuntime::default();
        if let Some(state) = self.loaded(id).await {
            let state = state.lock().await;
            runtime.active_turn_id = state.active.as_ref().map(|turn| turn.id.clone());
            runtime.shell_worker = state.shell_worker;
            runtime.last_activity = state.last_activity;
            runtime.resident_alive = state
                .resident_claude
                .as_ref()
                .is_some_and(|resident| resident.lane.alive());
        }
        runtime.clients = self.hub.client_count(id);
        runtime
    }

    #[allow(dead_code)]
    // kept: not reachable from the Rust front door yet; wiring lands with the remaining no-node batches
    pub(crate) async fn busy(&self, id: &str) -> bool {
        self.runtime(id).await.busy()
    }

    #[allow(dead_code)]
    // kept: not reachable from the Rust front door yet; wiring lands with the remaining no-node batches
    pub(crate) async fn cancel(&self, id: &str) -> bool {
        match self.loaded(id).await {
            Some(session) => cancel_active(&session).await,
            None => false,
        }
    }

    /// The caller holds the session lifecycle lock. Never let a Git/worktree
    /// operation run while an idle resident process still owns that workspace.
    pub(crate) async fn retire_idle_resident(&self, app: &App, id: &str) -> Result<(), String> {
        let Some(session) = self.loaded(id).await else {
            return Ok(());
        };
        let mut state = session.lock().await;
        if state.active.is_some() || state.shell_worker {
            return Err("session is still active".into());
        }
        retire_claude_resident(app, id, &mut state).await
    }

    /// Call with the lifecycle guard after the durable change. Existing
    /// sockets holding the old Arc must reject subsequent actions.
    pub(crate) async fn invalidate(&self, id: &str) -> Result<(), String> {
        loop {
            let found = self.loaded(id).await;
            let mut state = match &found {
                Some(state) => Some(state.clone().lock_owned().await),
                None => None,
            };
            let _records = self.records.lock().await;
            let current = self.loaded(id).await;
            match (&found, &current) {
                (Some(found), Some(current)) if Arc::ptr_eq(found, current) => {}
                (None, None) => {}
                _ => continue,
            }
            if let Some(state) = state.as_mut() {
                if state.active.is_some() || state.shell_worker || state.resident_claude.is_some() {
                    return Err("session is still active".into());
                }
                state.stored.record = V::Null;
            }
            self.sessions.lock().await.remove(id);
            self.hub.disconnect(id, 1000, "session updated");
            return Ok(());
        }
    }

    async fn session(&self, app: &App, id: &str) -> Result<Arc<Mutex<Session>>, String> {
        lifecycle::load_chat(app, id).await
    }

    pub(crate) fn publish(&self, id: &str, frame: V, replay: bool) {
        if frame.get("type") == Some(&V::from("error")) {
            let code = store::text(&frame, "code");
            let detail = api_contract::sanitize(
                frame.get("error").unwrap_or(&V::Null),
                &JsString::from(code.as_str()),
            );
            eprintln!("[multicc-gateway] native chat failed ({id}): {code}: {detail}");
        }
        if let Some(wire) = wire(&frame) {
            self.hub.publish(id, Bytes::from(wire), replay);
        }
    }

    /// Notify live AGY chat sessions following the global default account (no
    /// explicit `cliAccounts.agy` pin) that the default account changed so
    /// their quota bar refreshes immediately.
    pub(crate) async fn notify_agy_default_changed(&self) {
        let cells: Vec<(String, Arc<Mutex<Session>>)> = {
            let map = self.sessions.lock().await;
            map.iter()
                .filter_map(|(id, cell)| cell.get().cloned().map(|s| (id.clone(), s)))
                .collect()
        };
        for (id, cell) in cells {
            let should_notify = {
                let state = cell.lock().await;
                let record = &state.stored.record;
                let cli = store::text(record, "cli");
                let pinned = record
                    .get("cliAccounts")
                    .and_then(|accounts| accounts.get("agy"))
                    .is_some_and(js::truthy);
                cli == "agy" && !pinned
            };
            if should_notify {
                self.publish(
                    &id,
                    value(json!({
                        "type": "session_configuration_applied",
                        "sessionId": id,
                        "agyDefaultChanged": true,
                    })),
                    false,
                );
            }
        }
    }

    fn send(&self, connection: u64, frame: V) {
        if let Some(wire) = wire(&frame) {
            let _ = self.hub.send(connection, Frame::Text(Bytes::from(wire)));
        }
    }

    fn route(
        &self,
        turn: &str,
        record: &V,
        provider: Option<&provider::Provider>,
    ) -> Result<route::Route, (&'static str, String)> {
        self.route_attempt(turn, 1, record, provider)
    }

    fn route_attempt(
        &self,
        turn: &str,
        attempt_no: u32,
        record: &V,
        provider: Option<&provider::Provider>,
    ) -> Result<route::Route, (&'static str, String)> {
        if self.epoch.get().is_none() {
            let _ = self.epoch.set(new_id("rt")?);
        }
        let epoch = self.epoch.get().expect("route epoch installed");
        let generation = self.route_generation.fetch_add(1, Ordering::Relaxed) + 1;
        let attempt = new_id("attempt")?;
        Ok(route::Route::new_attempt(
            epoch, turn, &attempt, generation, attempt_no, record, provider,
        ))
    }
}

fn value(payload: Value) -> V {
    js::from_serde(&payload)
}

fn wire(frame: &V) -> Option<String> {
    js::json_stringify(&api_contract::ws_envelope(frame, &V::Undefined)?)
}

fn error_frame(code: &str, detail: &str) -> V {
    let message = api_contract::sanitize(&V::string(detail), &JsString::from_rust_str(code));
    V::object(vec![
        ("type", V::from("error")),
        ("code", V::from(code)),
        ("error", V::String(message)),
        ("providerRouteScope", V::from("host")),
    ])
}

fn is_role(row: &V, role: &str) -> bool {
    store::role(row).is_some_and(|value| value == role)
}

fn close(code: Option<u16>, reason: &str) -> Message {
    Message::Close(code.map(|code| CloseFrame {
        code: CloseCode::from(code),
        reason: reason.into(),
    }))
}

async fn send_message<S>(socket: &mut WebSocketStream<S>, message: Message) -> bool
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    matches!(
        tokio::time::timeout(SEND_TIMEOUT, socket.send(message)).await,
        Ok(Ok(()))
    )
}

async fn send_frame<S>(socket: &mut WebSocketStream<S>, frame: V) -> bool
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    match wire(&frame) {
        Some(wire) => send_message(socket, Message::Text(wire.into())).await,
        None => false,
    }
}

async fn close_socket<S>(socket: &mut WebSocketStream<S>, code: Option<u16>, reason: &str)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    if send_message(socket, close(code, reason)).await {
        let _ = tokio::time::timeout(CLOSE_GRACE, async {
            while let Some(Ok(message)) = socket.next().await {
                if matches!(message, Message::Close(_)) {
                    break;
                }
            }
        })
        .await;
    }
}

async fn refuse<S>(socket: &mut WebSocketStream<S>, frame: V)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    if send_frame(socket, frame).await {
        close_socket(socket, None, "").await;
    }
}

pub async fn serve<S>(app: Arc<App>, request: ConnectionRequest, mut socket: WebSocketStream<S>)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let id = request
        .session
        .as_deref()
        .filter(|id| !id.is_empty())
        .unwrap_or("_default");
    let mut facts = request.facts(&app).await;
    let initial = ws_admission::plan(&facts);
    if !initial.contains(&ws_admission::Step::Accept) {
        send_refusal(&mut socket, initial).await;
        return;
    }
    if request.path == crate::ws_chat::AUX_PATH {
        if let Some(rt) = app.aux_jobs.get() {
            rt.serve_socket(&app.data_root, &mut socket).await;
        }
        return;
    }
    if request.path == crate::ws_chat::AIR_PATH {
        air::serve(&app, &request, &mut socket).await;
        return;
    }
    let lifecycle = app.native_chat.lock_lifecycle(id).await;
    let (admitted, permission) = match lifecycle::admit_chat(&app, id, &mut facts).await {
        Ok(lifecycle::ChatAdmission::Accepted { record, permission }) => (record, permission),
        Ok(lifecycle::ChatAdmission::OpenError(error)) => {
            drop(lifecycle);
            refuse(&mut socket, error).await;
            return;
        }
        Ok(lifecycle::ChatAdmission::Refused(steps)) => {
            drop(lifecycle);
            send_refusal(&mut socket, steps).await;
            return;
        }
        Err(error) => {
            drop(lifecycle);
            refuse(
                &mut socket,
                error_frame("session_state_unavailable", &error),
            )
            .await;
            return;
        }
    };
    // A directory move may have completed before we acquired the lifecycle
    // guard. Check the ticket against the current record before loading it.
    facts.addressed_directory_id = optional_text(&admitted, "dirId");
    let steps = ws_admission::plan(&facts);
    if !steps.contains(&ws_admission::Step::Accept) {
        drop(lifecycle);
        send_refusal(&mut socket, steps).await;
        return;
    }
    let bound_task = optional_text(&admitted, "taskBoundTaskId");
    let shell_route = ShellRoute {
        id: request.shell.as_deref(),
        required: request.shell.is_some() || js::truthy_opt(admitted.get("taskBoundTaskId")),
    };
    // Scoped reads span transcripts owned by other executions. Order the
    // snapshot and subscription together against cross-execution hiding.
    let history_guard = if request.shell.is_some() {
        Some(app.native_chat.history_order.lock().await)
    } else {
        None
    };
    let session = match app.native_chat.session(&app, id).await {
        Ok(session) => session,
        Err(error) => {
            drop(lifecycle);
            refuse(
                &mut socket,
                error_frame("session_state_unavailable", &error),
            )
            .await;
            return;
        }
    };
    let (mut attached, frames, queue, machine_grant) = {
        let mut state = session.lock().await;
        if let Err(error) = lifecycle::refresh_admitted_chat(&app, id, &mut state, &admitted).await
        {
            drop(state);
            drop(lifecycle);
            let code = match error.as_str() {
                "session not found" => "session_not_found",
                "session is still active" => "session_busy",
                "chat session scope changed; reconnect required" => "session_scope_changed",
                _ => "session_state_unavailable",
            };
            refuse(&mut socket, error_frame(code, &error)).await;
            return;
        }
        facts.addressed_directory_id = optional_text(&state.stored.record, "dirId");
        let steps = ws_admission::plan(&facts);
        if !steps.contains(&ws_admission::Step::Accept) {
            drop(state);
            drop(lifecycle);
            send_refusal(&mut socket, steps).await;
            return;
        }
        let machine_grant = steps.into_iter().find_map(|step| match step {
            ws_admission::Step::MachineGrant(id) => Some(id),
            _ => None,
        });
        let shell_history = if let Some(shell_id) = request.shell.clone() {
            let share = !permission.is_empty()
                || initial
                    .iter()
                    .any(|step| matches!(step, ws_admission::Step::SharePermission(Some(_))));
            let history = if share {
                Err("Shell history is unavailable through a session share".into())
            } else {
                let root = app.data_root.clone();
                let id = id.to_owned();
                let archive = request.archive;
                match lifecycle::snapshot_records(&app).await {
                    Ok(records) => {
                        shell::blocking(move || {
                            store::shell_history(&root, &records, &shell_id, &id, archive)
                        })
                        .await
                    }
                    Err(error) => Err(error),
                }
            };
            match history {
                Ok(history) => Some(history),
                Err(error) => {
                    drop(state);
                    drop(lifecycle);
                    refuse(
                        &mut socket,
                        value(json!({"type":"error","code":"shell_scope_denied","error":error})),
                    )
                    .await;
                    return;
                }
            }
        } else {
            None
        };
        let root = app.data_root.clone();
        let session_id = id.to_owned();
        let record = state.stored.record.clone();
        let captured = shell::blocking(move || {
            let question = question::read(&root, &session_id, &record)?;
            let orchestration_file = root.join("orchestration.sqlite");
            let queue = multicc_core::orchestration_store::chat_queue_snapshot(
                &orchestration_file,
                &session_id,
            );
            let schedule_truth = multicc_core::orchestration_store::session_schedule_truth(
                &orchestration_file,
                &session_id,
            )
            .ok()
            .flatten();
            Ok((question, queue, schedule_truth))
        })
        .await;
        let (question, queue, schedule_truth) = match captured {
            Ok(captured) => captured,
            Err(error) => {
                drop(state);
                drop(lifecycle);
                refuse(
                    &mut socket,
                    error_frame("session_work_owner_unavailable", &error),
                )
                .await;
                return;
            }
        };
        let Some(attached) = app.native_chat.hub.attach(id, QUEUE_CAPACITY, QUEUE_BYTES) else {
            return;
        };
        if let Some(shell) = request.shell.as_deref().filter(|_| !request.archive) {
            app.native_chat.hub.watch_shell_history(&attached, shell);
        }
        drop(history_guard);
        let frames = frames::initial_frames(
            &app,
            id,
            &state,
            &attached,
            request.archive,
            shell_history,
            shell_route.required,
            schedule_truth.as_ref(),
            Some(&question.category),
        )
        .await;
        let mut frames = frames;
        if should_report_unverified_writer_on_attach(
            state.active.is_some(),
            state.shell_worker,
            &question.category,
        ) {
            if let Some(frame) = wire(&error_frame(
                "writer_stop_unverified",
                "The prior turn still owns its writer",
            )) {
                frames.push(frame);
            }
        }
        let last = question
            .category
            .get("lastResolvedUserInput")
            .unwrap_or(&V::Null);
        if let Some(frame) = wire(&multicc_core::session_question::replay(
            &question.pending,
            last,
        )) {
            frames.push(frame);
        }
        (attached, frames, queue, machine_grant)
    };
    drop(lifecycle);
    let resume_queue = queue.as_ref().is_ok_and(|frame| {
        store::text(frame, "state") == "idle"
            && matches!(frame.get("items"), Some(V::Array(items)) if !items.is_empty())
    });
    let queue = match queue {
        Ok(queue) => wire(&queue),
        Err(error) => {
            eprintln!("[multicc-gateway] chat queue snapshot failed: {error}");
            None
        }
    };
    for frame in frames.into_iter().chain(queue) {
        if *attached.connection.overflow.borrow() {
            close_socket(&mut socket, Some(1013), "slow_client").await;
            return;
        }
        if !send_message(&mut socket, Message::Text(frame.into())).await {
            return;
        }
    }
    if permission.is_empty() && resume_queue {
        if let Some(task) = bound_task {
            shell::wake(&app, id, &session, task).await;
        }
    }
    let mut ping = crate::ws_chat::heartbeat_interval();
    use multicc_core::workspace_sockets::{Heartbeat, HeartbeatTick};
    let mut heartbeat = Heartbeat::default();
    let revoked = async {
        match machine_grant {
            Some(id) => crate::ws_machines::wait_for_grant_revocation(&app.data_root, &id).await,
            None => std::future::pending::<()>().await,
        }
    };
    tokio::pin!(revoked);
    loop {
        tokio::select! {
            _ = &mut revoked => {
                close_socket(&mut socket, Some(4003), "电脑授权已撤销").await;
                break;
            }
            _ = attached.connection.overflow.changed() => {
                close_socket(&mut socket, Some(1013), "slow_client").await;
                break;
            }
            _ = ping.tick() => {
                if heartbeat.tick() != HeartbeatTick::Ping || !send_message(&mut socket, Message::Ping(Bytes::new())).await { break; }
            }
            frame = attached.connection.receiver.recv() => {
                let Some(frame) = frame else { break };
                match &frame.frame {
                    Frame::Text(data) => {
                        let Ok(text) = std::str::from_utf8(data) else { break };
                        if !send_message(&mut socket, Message::Text(text.into())).await {
                            if *attached.connection.overflow.borrow() {
                                close_socket(&mut socket, Some(1013), "slow_client").await;
                            }
                            break;
                        }
                    }
                    Frame::Close { code, reason } => {
                        close_socket(&mut socket, Some(*code), reason).await;
                        break;
                    }
                    Frame::Binary(_) => {}
                }
            }
            frame = socket.next() => match frame {
                Some(Ok(Message::Text(text))) => {
                    if let Ok(message) = js::json_parse(&text) {
                        input(&app, id, &session, (attached.connection.id, &admitted), &permission, message, shell_route).await;
                    }
                }
                Some(Ok(Message::Binary(data))) => {
                    if let Some(message) = std::str::from_utf8(&data).ok().and_then(|text| js::json_parse(text).ok()) {
                        input(&app, id, &session, (attached.connection.id, &admitted), &permission, message, shell_route).await;
                    }
                }
                Some(Ok(Message::Pong(_))) => heartbeat.on_pong(),
                Some(Ok(Message::Ping(_))) => { let _ = tokio::time::timeout(SEND_TIMEOUT, socket.flush()).await; }
                Some(Ok(Message::Close(_))) => {
                    let _ = tokio::time::timeout(SEND_TIMEOUT, socket.flush()).await;
                    break;
                }
                Some(Err(error)) => {
                    let protocol_close = match error {
                        WsError::Capacity(CapacityError::MessageTooLong { .. }) => Some((1009, "Max payload size exceeded")),
                        WsError::Utf8(_) => Some((1007, "invalid UTF-8 sequence")),
                        WsError::Protocol(_) => Some((1002, "protocol error")),
                        _ => None,
                    };
                    if let Some((code, reason)) = protocol_close {
                        let _ = send_message(&mut socket, close(Some(code), reason)).await;
                    }
                    break;
                }
                _ => break,
            },
        }
    }
}

async fn send_refusal<S>(socket: &mut WebSocketStream<S>, steps: Vec<ws_admission::Step>)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    for step in steps {
        match step {
            ws_admission::Step::SessionMissing => {
                send_frame(socket, value(json!({"type":"error","error":"Session does not exist.","data":"Session does not exist.\r\n"}))).await;
            }
            ws_admission::Step::Close { code, reason } => {
                close_socket(socket, code, reason.unwrap_or("")).await;
                break;
            }
            _ => {}
        }
    }
}

async fn input(
    app: &Arc<App>,
    id: &str,
    session: &Arc<Mutex<Session>>,
    client: (u64, &V),
    permission: &str,
    message: V,
    shell_route: ShellRoute<'_>,
) {
    let (connection, admitted) = client;
    let host = &app.native_chat;
    let kind = store::text(&message, "type");
    let kind = kind.as_str();
    match chat_ws_control::action(kind, permission) {
        chat_ws_control::Action::Pong => {
            host.send(connection, value(json!({"type":"pong"})));
            return;
        }
        chat_ws_control::Action::Ignore => return,
        chat_ws_control::Action::Continue => {}
    }
    let prompt = store::optional_text(&message, "text");
    use chat_ws_control::Command;
    let command = chat_ws_control::command(
        kind,
        permission,
        shell_route.required || message.get("taskShell") == Some(&V::Bool(true)),
        shell_route.id.is_some(),
        message.get("taskShell") == Some(&V::Bool(true)),
        prompt.is_some(),
    );
    if !lifecycle::admitted_scope_is_current(&*session.lock().await, admitted) {
        return;
    }
    match command {
        Command::Ignore | Command::Typing => {}
        Command::Cancel => {
            if !cancel_active(session).await {
                reconcile_unverified_stop(app, id, session).await;
            }
        }
        Command::ClearHistory => history::clear(app, id, None, connection, &message).await,
        Command::ClearShellHistory => {
            history::clear(app, id, shell_route.id, connection, &message).await;
        }
        Command::RequireShellRoute => {
            host.send(connection, frames::require_shell_route(id));
        }
        Command::RouteShellInput => {
            use multicc_core::task_shell::chat::Rejection;
            let client_id = property(&message, "clientMsgId");
            let root = app.data_root.clone();
            let shell = shell_route.id.map(ToOwned::to_owned);
            let execution = id.to_owned();
            let shared = !permission.is_empty();
            let input_message = message.clone();
            let replay = match app.session_records() {
                Ok(owner) => {
                    tokio::task::spawn_blocking(move || {
                        store::replay_shell_input(
                            &root,
                            &owner,
                            shell.as_deref(),
                            &execution,
                            shared,
                            &message,
                        )
                    })
                    .await
                }
                Err(error) => Ok(Err(Rejection::state("task_shell_failed", error))),
            };
            let (frame, queue_frame) = match replay {
                Ok(Ok(Some(frame))) => (frame, None),
                Ok(Err(error)) => (error.frame(client_id), None),
                Err(error) => (
                    Rejection::state("task_shell_failed", error.to_string()).frame(client_id),
                    None,
                ),
                Ok(Ok(None)) => {
                    submit_from_shell(app, id, session, shell_route, &input_message, shared).await
                }
            };
            let queued =
                if kind != "cancel" && frame.get("type") == Some(&V::from("task_shell_routed")) {
                    optional_text(&frame, "sessionId").zip(optional_text(&frame, "taskId"))
                } else {
                    None
                };
            host.send(connection, frame);
            if let Some((execution, task)) = queued {
                if let Some(queue_frame) = queue_frame {
                    host.publish(&execution, queue_frame, false);
                }
                if execution == id {
                    shell::wake(app, id, session, task).await;
                } else {
                    let target = {
                        let _lifecycle = host.lock_lifecycle(&execution).await;
                        host.session(app, &execution).await
                    };
                    if let Ok(target) = target {
                        shell::wake(app, &execution, &target, task).await;
                    }
                }
            }
        }
        Command::Message => {
            let prompt = prompt.expect("message command requires a prompt");
            if chat_ws_control::is_legacy_cancel(&prompt) {
                if !cancel_active(session).await {
                    reconcile_unverified_stop(app, id, session).await;
                }
            } else if let Err((code, message)) = admit(
                app,
                id,
                session,
                Some(client),
                &prompt,
                &js::to_serde(&message),
            )
            .await
            {
                host.send(connection, error_frame(code, &message));
            }
        }
    }
}

async fn submit_from_shell(
    app: &Arc<App>,
    addressed: &str,
    session: &Arc<Mutex<Session>>,
    route: ShellRoute<'_>,
    message: &V,
    shared: bool,
) -> (V, Option<V>) {
    let Some(shell_id) = route.id.filter(|_| !shared) else {
        return shell::submit(app, addressed, session, route, message, None).await;
    };
    let intent = multicc_core::task_shell::chat::intent(message);
    let (task, target) = match shell::linked_target(app, shell_id, addressed, intent).await {
        Ok(found) => found,
        Err(error) => return (shell::delivery_error(&error), None),
    };
    let target_session = if target == addressed {
        Arc::clone(session)
    } else {
        let _lifecycle = app.native_chat.lock_lifecycle(&target).await;
        match app.native_chat.session(app, &target).await {
            Ok(session) => session,
            Err(error) => return (shell::delivery_error(&error), None),
        }
    };
    shell::submit(app, &target, &target_session, route, message, Some(&task)).await
}

pub(crate) async fn shell_registry(app: &App, request: Value) -> Result<Value, String> {
    let root = app.data_root.clone();
    let records = app.session_records()?;
    shell::blocking(move || shell::registry(&root, &records, &request)).await
}

pub(crate) async fn shell_delivery(app: &Arc<App>, request: Value) -> Result<Value, String> {
    shell_http::deliver(app, request, None).await
}

pub(crate) async fn shell_system_delivery(
    app: &Arc<App>,
    task: &str,
    body: Value,
    source: &'static str,
) -> Result<Value, String> {
    shell_http::deliver(
        app,
        json!({"op":"task-message","taskId":task,"body":body}),
        Some(source),
    )
    .await
}

pub(crate) async fn adopt_first_tasks(app: &App) -> Result<(), String> {
    let root = app.data_root.clone();
    let owner = app.session_records()?;
    // The daemon runs adoption before accepting connections or waking queues.
    let updated = shell::blocking(move || first_tasks::migrate(&root, &owner)).await?;
    for id in updated {
        let _lifecycle = app.native_chat.lock_lifecycle(&id).await;
        app.native_chat.invalidate(&id).await?;
    }
    Ok(())
}

pub(crate) async fn recover_native_writers(app: &App) -> Vec<(String, Value)> {
    match turn_runtime::recover(app).await {
        Ok(recovered) => recovered,
        Err(error) => {
            eprintln!("[multicc-gateway] native chat writer recovery left pending work: {error}");
            Vec::new()
        }
    }
}

pub(crate) async fn recover_shell_queue(
    app: &Arc<App>,
    recovered_turns: Vec<(String, Value)>,
) -> Result<(), String> {
    let root = app.data_root.clone();
    let owner = app.session_records()?;
    let scheduler = app.orchestration.clone();
    let (candidates, recovered) = shell::blocking(move || scheduler.with(|queue| {
        let all = store::records(&owner)?;
        let mut prepared = queue.request("scheduleRecoverOwnedPrepareExperimental", &json!({"entries":[]}))?;
        let mut entries = Vec::new();
        for id in prepared["sessions"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            let record = store::lookup(&all, id).unwrap_or(&V::Null);
            let mut snapshot = question::read(&root, id, record)?;
            quota_guard::set(&mut snapshot.category, "recoveryRecordType", record.get("type").cloned().unwrap_or(V::Null));
            entries.push(json!({"sessionId":id,"initial":{
                "pendingQuestionJson":js::json_stringify_or_undefined(&snapshot.pending),
                "activeTurnJson":js::json_stringify_or_undefined(&snapshot.active),
                "categoryJson":js::json_stringify_or_undefined(&snapshot.category)}}));
        }
        if !entries.is_empty() {
            prepared = queue.request("scheduleRecoverOwnedPrepareExperimental", &json!({"entries":entries}))?;
        }
        if prepared["sessions"].as_array().is_some_and(|ids| !ids.is_empty()) {
            return Err(format!("schedule recovery backfill refused: {}", prepared["sessions"]));
        }
        let at = shell::now();
        queue.request("scheduleRecoverOwnedCommitExperimental", &json!({
            "expectedRevision":prepared["state"]["revision"],"expectedDataVersion":prepared["dataVersion"],
            "at":at,"updatedAt":at,"facts":prepared["facts"]}))?;
        let candidates = queue.request("dispatchRecoveryCandidates", &Value::Null)?;
        let mut outcomes = Vec::new();
        for candidate in candidates.as_array().into_iter().flatten() {
            outcomes.push(json!({
                "operationId":candidate["operationId"],
                "result":orchestration::recover_result(&root, candidate)?,
            }));
        }
        queue.request("dispatchRecover", &json!({"at":at,"outcomes":outcomes}))?;
        let tasks = shell::task_store(&root)?;
        let mut pending = Vec::new();
        for record in &all {
            // 恢复候选按「pump 真跑得了」筛，而不是按 claude 筛：codex 会话的
            // FIFO 同样归这条 shell worker 泵（supported_cli 两种车道都认）。
            // 只认 claude 会让 codex 会话重启后排队中的消息永远没人来取
            //（2026-12-05 实例：tsk_2e2f536f 的 continuation 卡了 1.5 小时）。
            if !shell::supported_cli(record) || record.get("taskExecutionSlot") == Some(&V::Bool(true)) {
                continue;
            }
            let id = store::text(record, "id");
            let task = tasks.chat_task_for_session(&id)?;
            let Some(task_id) = task["id"].as_str() else { continue; };
            let frame = multicc_core::orchestration_store::chat_queue_snapshot(
                &root.join("orchestration.sqlite"), &id,
            )?;
            if matches!(frame.get("items"), Some(V::Array(items)) if !items.is_empty()) {
                pending.push((id, task_id.to_owned()));
            }
        }
        let mut recovered = Vec::new();
        for (id, mut facts) in recovered_turns {
            if let Some(delivery) = facts["deliveryId"].as_str() {
                // A leased or requeued delivery still belongs to scheduler recovery.
                let completed: Result<bool, String> = (|| {
                    let pending = queue.request("count", &json!({
                        "collection":"outbox",
                        "options":{"where":{"id":delivery,"sessionId":id,"state":["pending","leased","running"]}}
                    }))?;
                    if pending.as_u64() != Some(0) {
                        return Ok(false);
                    }
                    let schedule = queue.request("schedulerQueue", &json!({"sessionId":id,"at":at}))?;
                    Ok(schedule["active"]["deliveryId"] != delivery
                        && schedule["active"]["entryId"] != delivery)
                })();
                match completed {
                    Ok(true) => (),
                    Ok(false) => continue,
                    Err(error) => {
                        eprintln!("[multicc-gateway] unattended delivery recovery ({id}): {error}");
                        continue;
                    }
                }
            }
            if let Some(facts) = facts.as_object_mut() {
                facts.remove("deliveryId");
            }
            recovered.push((id, facts));
        }
        Ok((pending, recovered))
    })).await?;
    for (id, facts) in recovered {
        report_unattended(app, &id, facts).await;
    }
    for (id, task) in candidates {
        if let Err(error) = air_workspace::restore(app, &id).await {
            eprintln!("[multicc-gateway] queued workspace recovery failed ({id}): {error}");
            continue;
        }
        let session = app.native_chat.session(app, &id).await?;
        shell::wake(app, &id, &session, task).await;
    }
    Ok(())
}

pub(crate) async fn question_access(app: &App, id: &str) -> Result<Option<bool>, String> {
    let owner = app.session_records()?;
    let key = JsString::from(id);
    shell::blocking(move || {
        Ok(owner
            .session(&key)?
            .map(|record| record.get("taskExecutionSlot") == Some(&V::Bool(true))))
    })
    .await
}

pub(crate) async fn dismiss_question(
    app: &App,
    id: &str,
    request_id: &str,
) -> Result<Value, String> {
    let _lifecycle = app.native_chat.lock_lifecycle(id).await;
    let state = app.native_chat.session(app, id).await?;
    let mut state = state.lock().await;
    lifecycle::refresh_chat(app, id, &mut state).await?;
    let scheduler = app.orchestration.clone();
    let session_id = id.to_owned();
    let record = state.stored.record.clone();
    let command = value(
        json!({"action":"resolve","requestId":request_id,"dismissed":true,
        "nativeDismissal":true,"streaming":state.active.is_some() || state.shell_worker}),
    );
    let result =
        shell::blocking(move || question::transition(&scheduler, &session_id, &record, command))
            .await?;
    if result.notification != V::Null {
        app.native_chat.publish(id, result.notification, false);
        return Ok(json!({"ok":true,"requestId":request_id,"resolution":"dismissed"}));
    }
    Ok(result.result)
}

async fn cancel_active(session: &Mutex<Session>) -> bool {
    session
        .lock()
        .await
        .active
        .as_mut()
        .and_then(Active::take_cancel)
        .is_some_and(|cancel| cancel.send(()).is_ok())
}

struct ReconcileOutcome {
    cleared: bool,
    wake_task: Option<String>,
}

/// Caller must already hold `app.native_chat.lock_lifecycle(id)` and must NOT
/// hold `session.lock()`. Never weakens writer fencing: only clears
/// `unverified_stop` once PID/birth and flock checks prove the writer exited.
async fn reconcile_unverified_stop_locked(
    app: &Arc<App>,
    id: &str,
    session: &Mutex<Session>,
) -> ReconcileOutcome {
    let (turn_id, record) = {
        let state = session.lock().await;
        if state.shell_worker {
            return ReconcileOutcome {
                cleared: false,
                wake_task: None,
            };
        }
        let Some(active) = state
            .active
            .as_ref()
            .filter(|active| active.unverified_stop)
        else {
            return ReconcileOutcome {
                cleared: false,
                wake_task: None,
            };
        };
        (active.id.clone(), state.stored.record.clone())
    };
    if turn_runtime::verify_unverified_writer_stopped(app, id, &record, &turn_id)
        .await
        .is_err()
    {
        return ReconcileOutcome {
            cleared: false,
            wake_task: None,
        };
    }
    let recovery = {
        let mut state = session.lock().await;
        let Some(active) = state
            .active
            .as_mut()
            .filter(|active| active.id == turn_id && active.unverified_stop)
        else {
            return ReconcileOutcome {
                cleared: false,
                wake_task: None,
            };
        };
        active
            .unverified_recovery
            .take()
            .unwrap_or_else(|| UnverifiedRecovery {
                outcome: chat_turn_host::Outcome::Failed("writer_stop_unverified".into()),
                prior_guard: None,
                attempt_id: String::new(),
                shell: None,
            })
    };
    let usage_durable = matches!(
        &recovery.outcome,
        chat_turn_host::Outcome::Result(event) if event["usage"].is_object()
    );
    let (phase, awaiting, text, unattended) =
        finish(app, id, session, &turn_id, recovery.outcome.clone()).await;
    let finalized = !session
        .lock()
        .await
        .active
        .as_ref()
        .is_some_and(|active| active.id == turn_id);
    if !finalized {
        let mut state = session.lock().await;
        if let Some(active) = state.active.as_mut().filter(|active| active.id == turn_id) {
            active.unverified_stop = true;
            active.unverified_recovery = Some(recovery);
        }
        return ReconcileOutcome {
            cleared: false,
            wake_task: None,
        };
    }
    turn_runtime::remove_guard(app, &turn_id).await;
    if let Some(guard) = recovery
        .prior_guard
        .as_deref()
        .filter(|guard| *guard != turn_id)
    {
        turn_runtime::remove_guard(app, guard).await;
    }
    let end = TurnEnd {
        id: turn_id,
        attempt: recovery.attempt_id,
        phase,
        awaiting,
        text,
        stopped: true,
        parked: false,
        usage_durable: usage_durable && phase == "succeeded",
        unattended,
    };
    if let Some((writer, delivery)) = recovery.shell {
        let mut completed = false;
        match writer.stop(true, Some(&end)).await {
            Ok(()) => {
                let fresh_record = session.lock().await.stored.record.clone();
                match turn_runtime::transition(
                    app,
                    id,
                    &fresh_record,
                    json!({"action":"completeNativeWriter","turnId":end.id}),
                )
                .await
                {
                    Ok(()) => match delivery.complete(&end).await {
                        Ok(()) => {
                            end.report_unattended(app, id).await;
                            shell::publish_queue_snapshot(app, id).await;
                            completed = true;
                        }
                        Err(error) => {
                            eprintln!(
                                "[multicc-gateway] unverified stop delivery complete failed ({id}): {error}"
                            );
                        }
                    },
                    Err(error) => {
                        eprintln!(
                            "[multicc-gateway] unverified stop writer complete failed ({id}): {error}"
                        );
                    }
                }
            }
            Err(error) => {
                eprintln!(
                    "[multicc-gateway] unverified stop workspace release failed ({id}): {error}"
                );
            }
        }
        ReconcileOutcome {
            cleared: true,
            wake_task: completed.then_some(delivery.task),
        }
    } else {
        end.report_unattended(app, id).await;
        ReconcileOutcome {
            cleared: true,
            wake_task: None,
        }
    }
}

async fn reconcile_unverified_stop(
    app: &Arc<App>,
    id: &str,
    session: &Arc<Mutex<Session>>,
) -> bool {
    let outcome = {
        let _lifecycle = app.native_chat.lock_lifecycle(id).await;
        reconcile_unverified_stop_locked(app, id, session).await
    };
    if let Some(task) = outcome.wake_task {
        shell::wake(app, id, session, task).await;
    }
    outcome.cleared
}

fn spawn_unverified_reconciler(
    app: Arc<App>,
    id: String,
    session: Arc<Mutex<Session>>,
    turn_id: String,
) {
    tokio::spawn(async move {
        const BACKOFF_SECS: [u64; 7] = [1, 2, 3, 5, 10, 15, 30];
        let mut step = 0usize;
        loop {
            let delay = Duration::from_secs(BACKOFF_SECS[step.min(BACKOFF_SECS.len() - 1)]);
            step = step.saturating_add(1);
            tokio::time::sleep(delay).await;
            if app.native_chat.draining.load(Ordering::Acquire) {
                return;
            }
            let still_target = {
                let state = session.lock().await;
                state
                    .active
                    .as_ref()
                    .is_some_and(|active| active.id == turn_id && active.unverified_stop)
            };
            if !still_target {
                return;
            }
            if reconcile_unverified_stop(&app, &id, &session).await {
                return;
            }
        }
    });
}

async fn admit(
    app: &Arc<App>,
    id: &str,
    session: &Arc<Mutex<Session>>,
    client: Option<(u64, &V)>,
    prompt: &str,
    incoming: &Value,
) -> Result<(), (&'static str, String)> {
    air_workspace::restore(app, id)
        .await
        .map_err(|error| ("session_workspace_unavailable", error))?;
    let _lifecycle = app.native_chat.lock_lifecycle(id).await;
    let mut state = session.lock().await;
    lifecycle::refresh_chat(app, id, &mut state)
        .await
        .map_err(|error| ("session_state_unavailable", error))?;
    let connection = if let Some((connection, admitted)) = client {
        if !lifecycle::admitted_scope_is_current(&state, admitted) {
            return Err((
                "session_scope_changed",
                "Chat session scope changed; reconnect required".into(),
            ));
        }
        Some(connection)
    } else {
        None
    };
    if connection.is_none() && store::text(&state.stored.record, "type") != "gateway" {
        return Err((
            "invalid_channel_gateway",
            "Channel target must be a gateway session".into(),
        ));
    }
    let client_id = incoming["clientMsgId"]
        .as_str()
        .filter(|value| !value.trim().is_empty());
    let answer = incoming["userInputRequestId"]
        .as_str()
        .map(js::js_trim)
        .filter(|id| !id.is_empty());
    let previous = client_id
        .and_then(|client_id| {
            state.stored.messages.iter().rev().find(|row| {
                is_role(row, "user")
                    && optional_text(row, "clientMsgId").as_deref() == Some(client_id)
            })
        })
        .cloned();
    let replayed_answer = if let Some(row) = previous {
        if answer.is_none() && row.get("userInputRequestId").is_none() {
            if store::text(&row, "content") != prompt {
                return Err((
                    "idempotency_conflict",
                    "Message does not match the saved submission".into(),
                ));
            }
            if let Some(connection) = connection {
                if store::is_codex(&state.stored.record) {
                    if let Some(ack) = codex_input_ack(app, id, &row).await {
                        app.native_chat.send(connection, ack);
                    }
                }
                app.native_chat.send(connection, metadata(&row));
            }
            return Ok(());
        }
        if optional_text(&row, "userInputRequestId").as_deref() != answer
            || store::text(&row, "content") != prompt
        {
            return Err((
                "idempotency_conflict",
                "Reply does not match the saved message".into(),
            ));
        }
        let (root, session_id, record) = (
            app.data_root.clone(),
            id.to_owned(),
            state.stored.record.clone(),
        );
        let snapshot = shell::blocking(move || question::read(&root, &session_id, &record))
            .await
            .map_err(|error| ("session_work_owner_unavailable", error))?;
        if optional_text(&snapshot.pending, "requestId").as_deref() != answer
            || !multicc_core::session_question::is_open(&snapshot.pending)
        {
            if let Some(connection) = connection {
                app.native_chat.send(connection, metadata(&row));
            }
            return Ok(());
        }
        Some(row)
    } else {
        None
    };
    if state
        .active
        .as_ref()
        .is_some_and(|turn| turn.unverified_stop)
    {
        drop(state);
        let _ = reconcile_unverified_stop_locked(app, id, session).await;
        state = session.lock().await;
    }
    if state.active.is_some() || state.shell_worker {
        return Err((
            "session_busy",
            "A turn is already running for this session".into(),
        ));
    }
    if !lifecycle::available(&state)
        || matches!(
            store::text(&state.stored.record, "workspaceState").as_str(),
            "hibernating" | "hibernated" | "thawing"
        )
    {
        return Err((
            "session_workspace_unavailable",
            "The session workspace is temporarily unavailable".into(),
        ));
    }
    if state
        .resident_claude
        .as_ref()
        .is_some_and(|resident| resident.writer.is_some())
    {
        retire_claude_resident(app, id, &mut state)
            .await
            .map_err(|error| ("writer_stop_unverified", error))?;
    }
    let mut launched = prepare_turn(
        app,
        id,
        &mut state,
        prompt,
        client_id,
        TurnInput::Direct {
            answer,
            incoming,
            previous: replayed_answer.clone(),
        },
    )
    .await;
    if matches!(&launched, Err(("resident_recycle_required", _))) {
        retire_claude_resident(app, id, &mut state)
            .await
            .map_err(|error| ("writer_stop_unverified", error))?;
        launched = prepare_turn(
            app,
            id,
            &mut state,
            prompt,
            client_id,
            TurnInput::Direct {
                answer,
                incoming,
                previous: replayed_answer,
            },
        )
        .await;
    }
    let launched = launched?;
    let app = Arc::clone(app);
    let prompt = prompt.to_owned();
    let session = Arc::clone(session);
    let id = id.to_owned();
    tokio::spawn(async move {
        let end = run_turn(&app, &id, &session, launched, &prompt, None).await;
        if end.parked {
            schedule_claude_resident_reap(&app, &id, &session, &end.id);
        }
        end.report_unattended(&app, &id).await;
    });
    Ok(())
}

struct RunningTurn {
    runner: TurnRunner,
    reference_seed: String,
    prefer_subtasks: bool,
    turn_id: String,
    attempt_id: String,
    prompt_uuid: String,
    cancelled: oneshot::Receiver<()>,
    provider: Option<provider::Provider>,
    provider_proxy: Option<provider::Proxy>,
    router_turn: crate::router_tools::Turn,
    relay: Option<provider::CliRelay>,
    record: V,
    cwd: PathBuf,
    claude_contract: Option<String>,
    role_prompt: Option<String>,
}

enum TurnRunner {
    Claude(Box<multicc_core::claude_process::StartInput>),
    Codex(Box<codex::Launch>),
    Cli(Box<cli_runner::Launch>),
}

fn codex_requires_provider_host(record: &V) -> bool {
    let provider = record.get("provider");
    let non_string_provider = js::truthy_opt(provider) && !matches!(provider, Some(V::String(_)));
    let unsupported_selection = record
        .get("providerSelection")
        .filter(|raw| js::truthy(raw))
        .is_some_and(|raw| js::to_serde(raw)["mode"] != "auto");
    non_string_provider || unsupported_selection
}

enum TurnInput<'a> {
    Direct {
        answer: Option<&'a str>,
        incoming: &'a Value,
        previous: Option<V>,
    },
    Shell(&'a shell::Delivery, &'a shell::Writer),
}

async fn apply_auto_cross_cli_switch_record(
    app: &App,
    id: &str,
    target_cli: &str,
    target_model: Option<&str>,
) -> Result<Option<V>, String> {
    let (_, availability) = launch::init_facts(
        app,
        &V::object(vec![("cli", V::from(target_cli))]),
        target_model,
    )
    .await;
    if availability[target_cli]["available"] != true {
        return Ok(None);
    }
    let root = app.data_root.clone();
    let home = app.home_dir.clone();
    let session_id = id.to_owned();
    let target = target_cli.to_owned();
    let model = target_model.map(ToOwned::to_owned);
    let _records = app.native_chat.records.lock().await;
    let owner = app.session_records()?;
    let updated = shell::blocking(move || {
        store::update_record(&owner, &session_id, |record| {
            let mut row = js::to_serde(record);
            if cli_handoff::apply_auto_switch(
                &root,
                &home,
                &session_id,
                &mut row,
                &target,
                model.as_deref(),
            )
            .is_ok()
            {
                *record = js::from_serde(&row);
            }
        })
    })
    .await?;
    drop(_records);
    let updated_json = js::to_serde(&updated);
    if multicc_core::cli_capability::name_of(updated_json["cli"].as_str().unwrap_or(""))
        != target_cli
    {
        return Ok(None);
    }
    if let Ok(event) = cli_handoff::switch_event(&updated_json, false) {
        app.native_chat.publish(id, value(event), false);
    }
    Ok(Some(updated))
}

async fn prepare_turn(
    app: &Arc<App>,
    id: &str,
    state: &mut Session,
    prompt: &str,
    client_id: Option<&str>,
    input: TurnInput<'_>,
) -> Result<RunningTurn, (&'static str, String)> {
    if app.native_chat.draining.load(Ordering::Acquire) {
        return Err(("session_busy", "The chat gateway is shutting down".into()));
    }
    history::consume_rotation(app, id, state)
        .await
        .map_err(|error| ("session_state_unavailable", error))?;
    let (delivery, writer, answer, previous) = match input {
        TurnInput::Direct {
            answer,
            incoming,
            previous,
        } => {
            lifecycle::apply_pending(app, id, state)
                .await
                .map_err(|error| ("session_state_unavailable", error))?;
            let record = &state.stored.record;
            if !store::is_supported_chat_cli(record) {
                return Err((
                    "chat_provider_unavailable",
                    format!("Unsupported chat CLI: {}", store::cli(record)),
                ));
            }
            if ["taskBoundTaskId", "experimentalMode"]
                .iter()
                .any(|field| js::truthy_opt(record.get(field)))
                || (js::truthy_opt(record.get("pendingCliHandoff"))
                    && history::pending_checkpoint(record).is_none())
                || incoming["unattended"].is_object()
                || incoming["goal"] == true
                || incoming["taskShell"] == true
            {
                return Err((
                    "chat_route_unavailable",
                    "This session or message requires the configured task or provider host".into(),
                ));
            }
            if prompt.len() > MAX_OUTPUT_BYTES {
                return Err((
                    "message_too_large",
                    "Chat message exceeds the input limit".into(),
                ));
            }
            (None, None, answer, previous)
        }
        TurnInput::Shell(delivery, writer) => {
            let previous = state
                .stored
                .messages
                .iter()
                .rev()
                .find(|row| {
                    is_role(row, "user")
                        && store::text(row, "deliveryId") == delivery.entry
                        && store::text(row, "content") == prompt
                })
                .cloned();
            (Some(delivery), Some(writer), None, previous)
        }
    };
    let root = app.data_root.clone();
    let session_id = id.to_owned();
    let record = state.stored.record.clone();
    let snapshot = shell::blocking(move || question::read(&root, &session_id, &record))
        .await
        .map_err(|error| ("session_work_owner_unavailable", error))?;
    if turn_runtime::pending_writer(&snapshot.category).is_some() {
        return Err((
            "session_busy",
            "The prior turn still owns its writer".into(),
        ));
    }
    if store::is_codex(&state.stored.record) && codex_requires_provider_host(&state.stored.record) {
        return Err((
            "chat_route_unavailable",
            "This Codex session requires the configured provider host".into(),
        ));
    }
    if let Some(answer) = answer {
        let pending = &snapshot.pending;
        let current = snapshot.category.get("userInputSignalTurnId");
        if optional_text(pending, "requestId").as_deref() != Some(answer)
            || (js::truthy_opt(current) && current != pending.get("turnId"))
        {
            return Err((
                "stale_control",
                "The question belongs to another turn".into(),
            ));
        }
        if !multicc_core::session_question::is_open(pending) {
            return Err((
                "answer_already_resolved",
                "The question has already been settled".into(),
            ));
        }
    }
    if let Some(target_cli) =
        provider::should_preempt_cross_cli(&app.data_root, &state.stored.record)
    {
        if let Ok(Some(updated)) =
            apply_auto_cross_cli_switch_record(app, id, &target_cli, None).await
        {
            lifecycle::refresh_live(state, updated, None).await;
        }
    }
    if let Err(error) = history::auto_rotate_idle_if_needed(app, id, state, answer.is_some()).await
    {
        eprintln!("[multicc-gateway] auto idle context rollover skipped ({id}): {error}");
    }
    let is_system_session = prompt_assembly::is_system_session(&state.stored.record);
    let has_pending_checkpoint = history::pending_checkpoint(&state.stored.record).is_some();
    let (turn_id, message_id, prompt_uuid) = (
        previous
            .as_ref()
            .and_then(|row| optional_text(row, "turnId"))
            .map_or_else(|| new_id("turn"), Ok)?,
        new_id("m")?,
        random_id::random_uuid_v4().map_err(|error| ("internal_error", error.to_string()))?,
    );
    let (mut runner, mut reference_seed) = if store::is_codex(&state.stored.record) {
        let thread = &state.stored.native_id;
        if !thread.is_empty() && !codex::valid_thread(thread) {
            return Err((
                "chat_provider_unavailable",
                "Invalid saved Codex thread ID".into(),
            ));
        }
        let options = codex::Launch {
            cwd: state.stored.cwd.clone(),
            home: app.home_dir.clone(),
            thread: (!thread.is_empty()).then(|| thread.clone()),
            model: optional_text(&state.stored.record, "model"),
            effort: optional_text(&state.stored.record, "effort"),
            proxy: None,
            artifact_env: Vec::new(),
        };
        let role = delivery
            .and_then(|delivery| delivery.role_prompt.clone())
            .or_else(|| optional_text(&state.stored.record, "rolePrompt"));
        let channel = prompt_assembly::assemble_channel_prompts(
            "codex",
            thread.is_empty(),
            role.as_deref(),
            is_system_session,
        );
        let mut context = channel.first_turn_prefix;
        if let Some(delivery) = delivery {
            context.push_str(
                &delivery
                    .reference_seed(thread.is_empty(), has_pending_checkpoint)
                    .await
                    .map_err(|error| ("task_shell_context_unavailable", error))?,
            );
        }
        (TurnRunner::Codex(Box::new(options)), context)
    } else if store::is_claude(&state.stored.record) {
        let mut options = launch::launch_options(state);
        let reference = match delivery {
            Some(delivery) => {
                if let Some(role) = delivery.role_prompt.as_ref() {
                    options.launch.system_prompt_append =
                        launch::compose_claude_system_prompt(Some(role), is_system_session);
                }
                delivery
                    .reference_seed(!options.launch.resume, has_pending_checkpoint)
                    .await
                    .map_err(|error| ("task_shell_context_unavailable", error))?
            }
            None => String::new(),
        };
        (TurnRunner::Claude(Box::new(options)), reference)
    } else {
        let cli = multicc_core::cli_capability::name_of(&store::cli(&state.stored.record));
        let native_id =
            (!state.stored.native_id.is_empty()).then(|| state.stored.native_id.clone());
        let is_first_turn = !state.native_started || native_id.is_none();
        let role = delivery
            .and_then(|delivery| delivery.role_prompt.clone())
            .or_else(|| optional_text(&state.stored.record, "rolePrompt"));
        let channel = prompt_assembly::assemble_channel_prompts(
            &cli,
            is_first_turn,
            role.as_deref(),
            is_system_session,
        );
        let cli_account_id = state
            .stored
            .record
            .get("cliAccounts")
            .and_then(|accounts| optional_text(accounts, &cli));
        let options = cli_runner::Launch {
            role_prompt: if prompt_assembly::uses_native_append_system_prompt(&cli) {
                channel.system_prompt_append
            } else {
                role.clone()
            },
            cli,
            cwd: state.stored.cwd.clone(),
            home: app.home_dir.clone(),
            data_root: app.data_root.clone(),
            native_id,
            is_first_turn,
            model: optional_text(&state.stored.record, "model"),
            effort: optional_text(&state.stored.record, "effort"),
            agent: optional_text(&state.stored.record, "agent"),
            cli_account_id,
            vendor_env: Vec::new(),
            redactions: Vec::new(),
            artifact_env: Vec::new(),
        };
        let mut context = channel.first_turn_prefix;
        if let Some(delivery) = delivery {
            context.push_str(
                &delivery
                    .reference_seed(is_first_turn, has_pending_checkpoint)
                    .await
                    .map_err(|error| ("task_shell_context_unavailable", error))?,
            );
        }
        (TurnRunner::Cli(Box::new(options)), context)
    };
    let fresh_native_turn = match &runner {
        TurnRunner::Claude(options) => !options.launch.resume,
        TurnRunner::Codex(options) => options.thread.is_none(),
        TurnRunner::Cli(options) => options.is_first_turn,
    };
    if let Some(handoff) = history::pending_checkpoint(&state.stored.record) {
        if fresh_native_turn || history::pending_rotation(&state.stored.record).is_none() {
            let checkpoint = multicc_core::cli_switch::render_handoff_prompt(Some(handoff))
                .map_err(|error| ("NATIVE_CONTEXT_ROTATION_FAILED", error))?;
            reference_seed.insert_str(0, &checkpoint.as_str_lossy());
        }
    }
    let curated_lines = if !is_system_session {
        if let Some(dir_id) = optional_text(&state.stored.record, "dirId") {
            let mem_root = crate::app::memory_auto::resolve_memory_root(app);
            let prompt_owned = prompt.to_owned();
            tokio::task::spawn_blocking(move || {
                crate::app::memory_auto::retrieve_curated_memory_lines(
                    &mem_root,
                    &dir_id,
                    &prompt_owned,
                )
            })
            .await
            .unwrap_or_default()
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };
    let active_cli = store::cli(&state.stored.record);
    let stored_ledger = prompt_assembly::load_ledger(&state.stored.record);
    let effective_ledger = multicc_core::prompt_ledger::effective_ledger(
        stored_ledger.as_ref(),
        &active_cli,
        &state.stored.native_id,
        !fresh_native_turn,
    );
    let auto_commit_on = state.stored.record.get("autoCommit") == Some(&V::Bool(true));
    let pending_ledger = prompt_assembly::apply_turn_dedup_overlays(
        &mut reference_seed,
        effective_ledger,
        is_system_session,
        auto_commit_on,
        &curated_lines,
    );
    let smart_waiting = matches!(runner, TurnRunner::Claude(_))
        && provider::Provider::uses_smart_routing(&app.data_root, &state.stored.record);
    if smart_waiting {
        app.native_chat.publish(
            id,
            value(json!({
                "type": "message_admission_progress",
                "stage": "auto_provider_routing",
                "state": "waiting",
                "turnId": turn_id,
            })),
            false,
        );
    }
    let provider_res = match runner {
        TurnRunner::Claude(_) => {
            provider::Provider::load(app, &state.stored.record, Some(prompt)).await
        }
        TurnRunner::Codex(_) => provider::Provider::load(app, &state.stored.record, None).await,
        TurnRunner::Cli(_) => {
            provider::Provider::load_vendor(&app.data_root, &app.home_dir, &state.stored.record)
                .await
        }
    };
    let provider = match provider_res {
        Ok(provider) => provider,
        Err(error) => {
            if smart_waiting {
                app.native_chat.publish(
                    id,
                    value(json!({
                        "type": "message_admission_progress",
                        "stage": "auto_provider_routing",
                        "state": "failed",
                        "turnId": turn_id,
                        "code": "chat_provider_unavailable",
                        "rootCause": error,
                    })),
                    false,
                );
            }
            return Err(("chat_provider_unavailable", error));
        }
    };
    let claude_contract = match &runner {
        TurnRunner::Claude(options) => Some(launch::resident_contract(options, provider.as_ref())),
        _ => None,
    };
    let route = app
        .native_chat
        .route(&turn_id, &state.stored.record, provider.as_ref())?;
    let relay = provider
        .as_ref()
        .and_then(|provider| provider.cli_relay(app.public_port()));
    if let Some(resident) = &state.resident_claude {
        if relay.is_some() || claude_contract.as_deref() != Some(resident.contract.as_str()) {
            return Err((
                "resident_recycle_required",
                "Claude session configuration changed".into(),
            ));
        }
    }
    let initial_provider = provider.clone();
    let provider_proxy = match (provider, &mut runner) {
        (Some(provider), TurnRunner::Claude(options)) if relay.is_some() => {
            provider.apply_claude_model(&mut options.launch);
            None
        }
        (Some(provider), TurnRunner::Codex(options)) if relay.is_some() => {
            options.model = provider.model.clone();
            None
        }
        (Some(provider), TurnRunner::Claude(options)) => Some(
            provider
                .open(&mut options.launch, id)
                .await
                .map_err(|error| ("chat_provider_unavailable", error.to_string()))?,
        ),
        (None, TurnRunner::Claude(options)) => {
            let explicit_official = optional_text(&state.stored.record, "provider")
                .as_deref()
                .is_some_and(|pid| provider::is_legacy_claude_official(&app.data_root, pid));
            launch::apply_claude_settings_override(
                &app.data_root,
                id,
                &mut options.launch,
                explicit_official,
            );
            None
        }
        (Some(provider), TurnRunner::Codex(options)) => {
            let home = codex::managed_home(&app.home_dir, id)
                .await
                .map_err(|error| ("chat_provider_unavailable", error))?;
            options.model = provider.model.clone();
            let subagent_model = provider.subagent.as_deref().map(|sub| sub.model.clone());
            let (proxy, endpoint, token) = provider
                .start_proxy(id)
                .await
                .map_err(|error| ("chat_provider_unavailable", error.to_string()))?;
            options.proxy = Some(codex::Managed {
                home,
                endpoint,
                token,
                subagent_model,
            });
            Some(proxy)
        }
        (Some(provider), TurnRunner::Cli(options)) => {
            if let Some(model) = provider.model {
                options.model = Some(model);
            }
            options.vendor_env = provider.vendor_env;
            options.redactions = provider.vendor_redactions;
            None
        }
        _ => None,
    };
    if let TurnRunner::Codex(options) = &mut runner {
        let home = app.home_dir.clone();
        let effort = options.effort.clone();
        let model = options.model.clone();
        let cli = "codex";
        options.effort = shell::blocking(move || {
            Ok(launch::codex_effort(
                cli,
                &home,
                effort.as_deref(),
                model.as_deref(),
            ))
        })
        .await
        .map_err(|error| ("chat_provider_unavailable", error))?;
    }
    let attempt_id = store::text(&route.scope, "routeAttemptId");
    let router_turn = crate::router_tools::Turn {
        session_id: id.to_owned(),
        turn_id: turn_id.clone(),
        origin_dispatch_id: delivery
            .and_then(|delivery| delivery.origin_dispatch.clone())
            .unwrap_or_default(),
        request_id: delivery
            .and_then(shell::Delivery::shell_receipt)
            .unwrap_or(&attempt_id)
            .to_owned(),
        task_id: delivery
            .map(|delivery| delivery.task.clone())
            .unwrap_or_default(),
        user_text: prompt.to_owned(),
        task_start: delivery.is_some_and(|delivery| delivery.task_start),
        image_bridge: false,
    };
    let mut user = value(
        json!({"role":"user", "content":prompt, "ts":auth_runtime::now_ms(), "turnId":turn_id}),
    );
    if let Some(client_id) = client_id {
        quota_guard::set(&mut user, "clientMsgId", V::from(client_id));
    }
    if let Some(delivery) = delivery {
        quota_guard::set(&mut user, "taskId", V::from(delivery.task.as_str()));
        quota_guard::set(&mut user, "deliveryId", V::from(delivery.entry.as_str()));
        quota_guard::set(&mut user, "taskStart", V::Bool(delivery.task_start));
        quota_guard::set(&mut user, "taskSource", V::from(delivery.source.as_str()));
        if let Some(origin) = delivery.origin_dispatch.as_deref() {
            quota_guard::set(&mut user, "originDispatchId", V::from(origin));
        }
        quota_guard::set(&mut user, "taskText", V::from(prompt));
    }
    quota_guard::set(&mut user, "id", V::from(message_id));
    if let Some(answer) = answer {
        quota_guard::set(&mut user, "userInputRequestId", V::from(answer));
    }
    if let Some(previous) = previous {
        user = previous;
    } else {
        save_row(&mut state.stored, user.clone())
            .await
            .map_err(|message| ("message_not_durable", message))?;
        let app_refresh = app.clone();
        tokio::spawn(async move {
            let _ = crate::app::air_routes::native::refresh_after_write(&app_refresh).await;
        });
    }
    let handoff_schedule = if let Some(delivery) = delivery {
        Some(
            delivery
                .handoff()
                .await
                .map_err(|message| ("chat_handoff_failed", message))?,
        )
    } else {
        None
    };
    let session_id = id.to_owned();
    let record = state.stored.record.clone();
    let admission_record = record.clone();
    let scheduler = app.orchestration.clone();
    let command = value(
        json!({"action":"beginTurn","expectedVersion":snapshot.version,"turnId":turn_id,
        "originContinue":delivery.is_some_and(|delivery| delivery.answer) || answer.is_some(),"answerRequestId":answer,
        "nativeWriter": turn_runtime::reservation(&turn_id, &attempt_id, writer.map(shell::Writer::facts)),
        "activeTurn":{"_activeTurn":{"turnId":turn_id},"isStreaming":true,
            "_currentTaskId":delivery.map(|delivery| &delivery.task)}}),
    );
    let question =
        shell::blocking(move || question::transition(&scheduler, &session_id, &record, command))
            .await
            .map_err(|error| ("session_work_owner_unavailable", error))?;
    if question.result["ok"] != true {
        return Err(("stale_control", question.result.to_string()));
    }
    let host = &app.native_chat;
    let root = app.data_root.clone();
    let workspace = app.workspace_stream.clone();
    let record = js::to_serde(&state.stored.record);
    match shell::blocking(move || {
        crate::app::docs_memory_routes::notes::take_pending_notes(&workspace, &root, &record)
    })
    .await
    {
        Ok(Some((notes, remaining))) => {
            reference_seed.push_str(&notes);
            host.publish(
                id,
                value(json!({"type":"note_pending","sessionId":id,"count":remaining})),
                false,
            );
        }
        Ok(None) => {}
        Err(error) => eprintln!("[multicc/notes] deliver: {error}"),
    }
    if question.notification != V::Null {
        host.publish(id, question.notification, false);
    }
    let codex = store::is_codex(&state.stored.record);
    let claude = store::is_claude(&state.stored.record);
    if let (Some(delivery), Some(started)) = (delivery, handoff_schedule.as_ref()) {
        // Emit an authoritative CLI-agnostic `session_queue` `started` transition
        // whenever a queued FIFO continuation begins (including Claude). Idle
        // immediate Claude sends skip the extra queue frame and proceed straight
        // to `chat_msg_meta` / `stream_start`, while non-Claude lanes still emit
        // their `queued: false` ACK with `entryId`.
        if delivery.was_queued {
            host.publish(
                id,
                delivery.queue_event_frame("started", started, None),
                false,
            );
        } else if !claude {
            host.publish(
                id,
                delivery.queue_event_frame("queued", started, Some(false)),
                false,
            );
        }
    } else if !claude {
        if let Some(ack) = codex_input_ack(app, id, &user).await {
            host.publish(id, ack, false);
        }
    }
    host.publish(id, metadata(&user), false);
    let (cancel, cancelled) = oneshot::channel();
    let mut selected = route.event(id, "selected", "none");
    quota_guard::set(&mut selected, "reasonCode", V::from("route_resolved"));
    state.last_activity = Some(auth_runtime::now_ms() as u64);
    host.role_snapshots.lock().await.remove(id);
    state.active = Some(Active {
        id: turn_id.clone(),
        task: delivery.map(|delivery| delivery.task.clone()),
        delivery: delivery.map(|delivery| delivery.entry.clone()),
        route,
        start: Instant::now(),
        cancel: Some(cancel),
        cancel_source: None,
        router_lease: None,
        remote_progress: None,
        content: String::new(),
        delta: String::new(),
        tools: Vec::new(),
        tools_bytes: 0,
        observed_roles: usage::ObservedRoles::default(),
        pending_ledger: (!is_system_session).then_some(pending_ledger),
        error: None,
        timeline: (!claude)
            .then(|| multicc_core::turn_progress::timeline::Timeline::new(auth_runtime::now_ms())),
        live_trace: multicc_core::turn_progress::live_trace::LiveTrace::new(turn_id.clone()),
        unverified_stop: false,
        unverified_recovery: None,
    });
    let role_prompt = delivery.and_then(|d| d.role_prompt.clone());
    // Cancel any in-flight Aux turn classifier from the previous turn so a stale
    // verdict can never race with or overwrite the new running turn.
    crate::app::turn_classify::cancel_for_session(app, id).await;
    // Clear any stale `apiError` / `E` classify state or previous turn's `goalState`
    // on disk at turn start so page refreshes, chat bars, and Air task headers
    // reflect the active running turn.
    let had_stale_error_state = state.stored.record.get("taskState").is_some_and(|t| {
        js::truthy_opt(t.get("apiError"))
            || store::text(t, "classifyState") == "E"
            || store::text(t, "runState") == "error"
    });
    let had_prior_goal_state = state
        .stored
        .record
        .get("taskState")
        .is_some_and(|t| js::truthy_opt(t.get("goalState")));
    if !is_system_session || delivery.is_some() || had_stale_error_state || had_prior_goal_state {
        let session_id = id.to_owned();
        let start_turn_id = turn_id.clone();
        let task_opt = delivery.map(|d| d.task.clone());
        let now_start = auth_runtime::now_ms();
        let prev_task_state = state
            .stored
            .record
            .get("taskState")
            .map(js::to_serde)
            .unwrap_or(Value::Null);
        let dir_id = optional_text(&state.stored.record, "dirId");
        let _records = host.records.lock().await;
        let updated = match app.session_records() {
            Ok(owner) => {
                let task_for_record = task_opt.clone();
                shell::blocking(move || {
                    store::update_record(&owner, &session_id, |record| {
                        let mut ts = record
                            .get("taskState")
                            .filter(|s| matches!(s, V::Object(_)))
                            .cloned()
                            .unwrap_or_else(|| V::Object(Vec::new()));
                        let prev_classify = store::text(&ts, "classifyState");
                        if let Some(task) = task_for_record {
                            quota_guard::set(&mut ts, "taskId", V::from(task));
                        }
                        quota_guard::set(&mut ts, "userInputSignalTurnId", V::from(start_turn_id));
                        quota_guard::set(&mut ts, "apiError", V::Null);
                        quota_guard::set(&mut ts, "cancelledAt", V::Null);
                        quota_guard::set(&mut ts, "cancelReason", V::Null);
                        quota_guard::set(&mut ts, "goalState", V::Null);
                        quota_guard::set(&mut ts, "goalStateManualAt", V::Null);
                        quota_guard::set(&mut ts, "classifyState", V::from("P"));
                        if prev_classify != "P" {
                            quota_guard::set(&mut ts, "classifyUpdatedAt", V::Number(now_start));
                        }
                        quota_guard::set(&mut ts, "runState", V::from("running"));
                        quota_guard::set(&mut ts, "startedAt", V::Number(now_start));
                        quota_guard::set(record, "taskState", ts);
                    })
                })
                .await
            }
            Err(error) => Err(error),
        };
        drop(_records);
        match updated {
            Ok(record) => {
                let next_task_state = record
                    .get("taskState")
                    .map(js::to_serde)
                    .unwrap_or(Value::Null);
                lifecycle::refresh_live(state, record, None).await;
                let _ = crate::app::standalone_events::emit_task_state_changes(
                    app,
                    id,
                    dir_id.as_deref(),
                    Some(&prev_task_state),
                    Some(&next_task_state),
                )
                .await;
            }
            Err(error) => {
                eprintln!("[multicc-gateway] unable to stamp running taskState ({id}): {error}");
            }
        }
        if let Some(task) = task_opt {
            let root = app.data_root.clone();
            if let Err(error) = shell::blocking(move || {
                let _ = first_tasks::sync_task_board_run_state(&root, &task, "running", now_start)?;
                Ok(())
            })
            .await
            {
                eprintln!(
                    "[multicc-gateway] unable to sync task_board running state ({id}): {error}"
                );
            }
        }
    }
    host.hub.clear_replay(id);
    let turn = state.active.as_ref().expect("installed turn");
    if turn.task.is_some() || codex || !claude {
        let goal = if turn.task.is_some() { prompt } else { "" };
        host.publish(id, turn.attribute(frames::notify("running", goal)), false);
    }
    host.publish(
        id,
        turn.attribute(value(json!({"type":"stream_start","turnId":turn_id}))),
        false,
    );
    if had_stale_error_state || had_prior_goal_state || frames::task_state(&state.stored).is_some()
    {
        host.publish(
            id,
            turn.attribute(frames::task_state_payload(&state.stored)),
            false,
        );
    }
    host.publish(id, turn.attribute(selected), false);
    if let Some((payload, content)) = initial_provider
        .as_ref()
        .and_then(|provider| provider.auto_route_payload("selected", None))
    {
        let note_client_msg_id = format!("auto-route-{turn_id}-1");
        let task_id = delivery.map(|d| d.task.as_str());
        let (note_row, auto_route_frame) =
            build_auto_route_artifacts(&turn_id, &note_client_msg_id, task_id, payload, content);
        let already_saved = state.stored.messages.iter().rev().any(|row| {
            optional_text(row, "clientMsgId").as_deref() == Some(note_client_msg_id.as_str())
        });
        if !already_saved {
            if let Err(error) = save_row(&mut state.stored, note_row).await {
                eprintln!("[multicc-gateway] unable to persist auto_route note ({id}): {error}");
            } else {
                let app_refresh = app.clone();
                tokio::spawn(async move {
                    let _ = crate::app::air_routes::native::refresh_after_write(&app_refresh).await;
                });
            }
        }
        if let Some(turn) = state.active.as_ref() {
            host.publish(id, turn.attribute(auto_route_frame), false);
        }
    }
    Ok(RunningTurn {
        runner,
        reference_seed,
        prefer_subtasks: state.stored.record.get("preferSubtasks") == Some(&V::Bool(true))
            && store::text(&state.stored.record, "type") != "aux",
        turn_id,
        attempt_id,
        prompt_uuid,
        cancelled,
        provider: initial_provider,
        provider_proxy,
        router_turn,
        relay,
        record: admission_record,
        cwd: state.stored.cwd.clone(),
        claude_contract,
        role_prompt,
    })
}

async fn codex_input_ack(app: &App, id: &str, row: &V) -> Option<V> {
    let client = optional_text(row, "clientMsgId")?;
    let root = app.data_root.clone();
    let id = id.to_owned();
    let snapshot = shell::blocking(move || {
        multicc_core::orchestration_store::chat_queue_snapshot(
            &root.join("orchestration.sqlite"),
            &id,
        )
    })
    .await;
    let mut frame = snapshot
        .unwrap_or_else(|_| value(json!({"type":"session_queue","state":"idle","items":[]})));
    quota_guard::set(&mut frame, "event", V::from("queued"));
    quota_guard::set(&mut frame, "queued", V::Bool(false));
    quota_guard::set(&mut frame, "clientMsgId", V::from(client));
    quota_guard::set(&mut frame, "message", property(row, "content"));
    Some(frame)
}

async fn run_turn(
    app: &Arc<App>,
    id: &str,
    session: &Arc<Mutex<Session>>,
    mut launched: RunningTurn,
    prompt: &str,
    scheduled: Option<(&shell::Writer, &shell::Delivery)>,
) -> TurnEnd {
    let host = &app.native_chat;
    let turn_id = launched.turn_id.clone();
    let mut provider_prompt = if launched.reference_seed.is_empty() {
        std::borrow::Cow::Borrowed(prompt)
    } else {
        std::borrow::Cow::Owned(format!("{}{prompt}", launched.reference_seed))
    };
    if launched.prefer_subtasks {
        provider_prompt
            .to_mut()
            .push_str(multicc_core::message_composer::SUBTASK_HINT);
    }
    let base_provider_prompt = provider_prompt.clone();
    let mut parked_resident: Option<ClaudeResident> = None;
    let mut prior_guard: Option<String> = None;
    let max_failover_attempts = provider::Provider::max_failover_attempts(&launched.record);
    let execution: Result<chat_turn_host::RunResult, String> = async {
        let remote_progress = if let Some(operation) = scheduled
            .and_then(|(_, delivery)| delivery.origin_dispatch.as_deref())
        {
            match crate::app::cross_machine_dispatch::remote_progress(app, id, operation).await {
                Ok(progress) => progress,
                Err(error) => {
                    eprintln!("[multicc-gateway] unable to bind cross-machine progress: {error}");
                    None
                }
            }
        } else {
            None
        };
        let router = {
            let mut state = session.lock().await;
            let active = state.active.as_mut()
                .filter(|active| active.id == turn_id && active.cancel.is_some())
                .ok_or("Turn is no longer active")?;
            active.remote_progress = remote_progress;
            active.router_lease = app.router_tools.get()
                .map(|router| router.issue(launched.router_turn))
                .transpose()
                .map_err(str::to_owned)?;
            active.router_lease.as_ref().map(|lease| lease.local_config())
        };
        let mut active_record = launched.record.clone();
        let writer_started_once = Arc::new(AtomicBool::new(false));
        let mut attempted_provider_ids: Vec<String> = Vec::new();
        let mut attempted_clis: Vec<String> = Vec::new();
        let mut attempt_no: u32 = 1;
        let mut retried_session_resume = false;
        let mut current_runner = launched.runner;
        let mut current_relay = launched.relay;
        let mut current_provider = launched.provider.take();
        let mut current_proxy = launched.provider_proxy.take();
        let mut current_contract = launched.claude_contract.clone();
        let mut current_cancelled = launched.cancelled;

        loop {
            let attempt_id = launched.attempt_id.clone();
            let is_claude_runner = matches!(&current_runner, TurnRunner::Claude(_));
            let was_claude_fresh =
                matches!(&current_runner, TurnRunner::Claude(opts) if !opts.launch.resume);
            let proxy_fault_flag = current_proxy
                .as_ref()
                .map(provider::Proxy::fault_recorded_flag);
            let resumed = session.lock().await.resident_claude.is_some();
            let started_flag = Arc::clone(&writer_started_once);
            let attempt_id_for_local = attempt_id.clone();
            let record_for_local = active_record.clone();
            let turn_id_ref = turn_id.as_str();
            let local_start = |pid| {
                let started_flag = Arc::clone(&started_flag);
                let attempt_id_for_local = attempt_id_for_local.clone();
                let record_for_local = record_for_local.clone();
                async move {
                    if started_flag.load(Ordering::Acquire) {
                        turn_runtime::local_restart(
                            app,
                            id,
                            &record_for_local,
                            turn_id_ref,
                            &attempt_id_for_local,
                            pid,
                        )
                        .await?;
                        if let Some((writer, delivery)) = scheduled {
                            writer
                                .restarted(Some(pid), turn_id_ref, &attempt_id_for_local, delivery)
                                .await?;
                        }
                    } else {
                        turn_runtime::local_start(app, id, &record_for_local, turn_id_ref, pid)
                            .await?;
                        if let Some((writer, delivery)) = scheduled {
                            writer
                                .started(
                                    Some(pid),
                                    turn_id_ref,
                                    &attempt_id_for_local,
                                    delivery,
                                    resumed,
                                )
                                .await?;
                        }
                        started_flag.store(true, Ordering::Release);
                    }
                    Ok(())
                }
            };

            let mut attempt_result = if let Some(relay) = current_relay.take() {
                let started_flag = Arc::clone(&writer_started_once);
                let attempt_id_for_remote = attempt_id.clone();
                let record_for_remote = active_record.clone();
                let remote_start = async move {
                    if started_flag.load(Ordering::Acquire) {
                        if let Some((writer, delivery)) = scheduled {
                            writer
                                .restarted(None, turn_id_ref, &attempt_id_for_remote, delivery)
                                .await?;
                        }
                        turn_runtime::remote_restart(
                            app,
                            id,
                            &record_for_remote,
                            turn_id_ref,
                            &attempt_id_for_remote,
                        )
                        .await
                    } else {
                        if let Some((writer, delivery)) = scheduled {
                            writer
                                .started(None, turn_id_ref, &attempt_id_for_remote, delivery, false)
                                .await?;
                        }
                        turn_runtime::transition(
                            app,
                            id,
                            &record_for_remote,
                            json!({"action":"startNativeWriter","turnId":turn_id_ref,"transport":"remote"}),
                        )
                        .await?;
                        started_flag.store(true, Ordering::Release);
                        Ok(())
                    }
                };
                use crate::cli_relay_client::{RelayCli, RelayTurn};
                let (cli, relay_base, token, start) = match (relay, current_runner) {
                    (provider::CliRelay::Claude(target), TurnRunner::Claude(options)) => {
                        let effective = launch::relay_options(&options, &provider_prompt);
                        (RelayCli::Claude, target.relay_base_url, target.relay_auth_token, json!({
                            "model":effective.model,"effort":effective.effort,"sessionId":effective.session_id,
                            "resume":effective.resume,"systemPromptAppend":effective.system_prompt_append
                        }))
                    }
                    (provider::CliRelay::Codex(target), TurnRunner::Codex(options)) => {
                        let effective = options.relay_options(&provider_prompt);
                        (RelayCli::Codex, target.relay_base_url, target.relay_auth_token, json!({
                            "model":effective.model,"effort":effective.effort,"threadId":effective.thread_id
                        }))
                    }
                    _ => return Err("CLI relay does not match the selected runner".to_owned()),
                };
                turn_runtime::run_relay(
                    app, id, session, turn_id_ref, &attempt_id,
                    RelayTurn {
                        cli, base_url: &relay_base, token: &token, cwd: &launched.cwd,
                        prompt: &provider_prompt, start,
                    },
                    router.clone(), current_cancelled, remote_start,
                )
                .await
            } else {
                let guard = turn_runtime::local_guard(app, turn_id_ref).await?;
                let artifact_env = launch::artifact_env(app, id, router.as_ref());
                match current_runner {
                    TurnRunner::Claude(mut options) => {
                        options.writer = Some(guard);
                        if let Some(router) = &router {
                            launch::configure_router(&mut options, router)?;
                        }
                        options.launch.env.extend(artifact_env.into_iter().map(|(key, value)| {
                            (key.to_owned(), json!(value.to_string_lossy()))
                        }));
                        if !resumed {
                            launch::prepare_history(app, &options).await;
                        }
                        let _tool = question::open(&mut options.launch, app, session, id, turn_id_ref).await?;
                        let previous = session.lock().await.resident_claude.take();
                        if prior_guard.is_none() {
                            prior_guard = previous.as_ref().map(|resident| resident.guard_turn.clone());
                        }
                        let (result, resident) = claude_resident::run(
                            *options,
                            previous,
                            current_proxy.take(),
                            scheduled.map(|(writer, _)| writer.clone()),
                            turn_id_ref,
                            current_contract.clone().unwrap_or_default(),
                            &provider_prompt,
                            &launched.prompt_uuid,
                            current_cancelled,
                            router.as_ref(),
                            |event| observe(host, id, session, turn_id_ref, event),
                            local_start,
                        )
                        .await;
                        parked_resident = resident;
                        result
                    }
                    TurnRunner::Codex(mut options) => {
                        options.artifact_env = artifact_env;
                        let res = codex::run_owned(
                            *options,
                            &provider_prompt,
                            current_cancelled,
                            router.as_ref(),
                            Some(&guard),
                            |event| turn_runtime::codex_event(app, id, session, turn_id_ref, event),
                            local_start,
                        )
                        .await;
                        drop(current_proxy.take());
                        res
                    }
                    TurnRunner::Cli(mut options) => {
                        options.artifact_env = artifact_env;
                        let res = cli_runner::run_owned(
                            *options,
                            &provider_prompt,
                            current_cancelled,
                            router.as_ref(),
                            Some(&guard),
                            |event| turn_runtime::codex_event(app, id, session, turn_id_ref, event),
                            local_start,
                        )
                        .await;
                        drop(current_proxy.take());
                        res
                    }
                }
            };
            drop(current_proxy.take());

            // Inspect whether this failed attempt can safely recover in-turn.
            if parked_resident.is_some() || !attempt_result.writer_stopped {
                break Ok(attempt_result);
            }
            let (is_failure, mut failure_detail, failure_code, explicit_result_error) = {
                let state = session.lock().await;
                let observed_err = state
                    .active
                    .as_ref()
                    .filter(|a| a.id == turn_id)
                    .and_then(|a| a.error.clone());
                match &attempt_result.outcome {
                    chat_turn_host::Outcome::Result(event)
                        if chat_turn_host::completed_result(event) && observed_err.is_none() =>
                    {
                        (false, String::new(), None, None)
                    }
                    chat_turn_host::Outcome::WaitingForUser
                    | chat_turn_host::Outcome::Cancelled => (false, String::new(), None, None),
                    chat_turn_host::Outcome::Result(event) => {
                        let explicit_errors = event["errors"]
                            .as_array()
                            .map(|errors| {
                                errors
                                    .iter()
                                    .filter_map(Value::as_str)
                                    .collect::<Vec<_>>()
                                    .join("\n")
                            })
                            .filter(|s| !s.trim().is_empty());
                        let detail = observed_err
                            .or_else(|| explicit_errors.clone())
                            .filter(|s| !s.is_empty())
                            .or_else(|| event["result"].as_str().map(ToOwned::to_owned))
                            .unwrap_or_default();
                        (
                            true,
                            detail,
                            event["subtype"].as_str().map(ToOwned::to_owned),
                            explicit_errors,
                        )
                    }
                    chat_turn_host::Outcome::Failed(error) => {
                        (true, error.clone(), None, Some(error.clone()))
                    }
                }
            };
            if !is_failure {
                break Ok(attempt_result);
            }

            let (fence, cancelled_by_user, active_cli, active_provider_id, active_provider_name, active_model, elapsed_ms, discarded_echo) = {
                let mut state = session.lock().await;
                let Some(active) = state.active.as_mut().filter(|a| a.id == turn_id) else {
                    break Ok(attempt_result);
                };
                let cli_val = property(&active.route.scope, "cli");
                let cli_canonical = multicc_core::cli_capability::name_of(
                    &js::js_to_string(&cli_val).to_string_lossy(),
                );
                // Any CLI that echoes a pre-output upstream error as regular
                // assistant text before failing must not lock the replay fence
                // or pollute the transcript with a fake partial bubble.
                let mut discarded_echo = None;
                if active.tools.is_empty() && (!active.content.is_empty() || !active.delta.is_empty()) {
                    let combined = format!("{}{}", active.content, active.delta);
                    if multicc_core::api_error_policy::is_pure_error_echo(
                        &cli_canonical,
                        &combined,
                        explicit_result_error.as_deref(),
                    ) {
                        active.content.clear();
                        active.delta.clear();
                        discarded_echo = Some(combined.trim().to_owned());
                    }
                }
                let fence = if !active.tools.is_empty() {
                    "tool_intent"
                } else if !active.content.is_empty() || !active.delta.is_empty() {
                    "visible_output"
                } else {
                    "none"
                };
                (
                    fence,
                    active.cancel.is_none(),
                    cli_val,
                    store::text(&active.route.scope, "providerId"),
                    js::js_to_string(&active.route.provider_name).to_string_lossy(),
                    match &active.route.model {
                        V::String(s) => {
                            let t = s.to_string_lossy();
                            (!t.is_empty()).then_some(t)
                        }
                        _ => None,
                    },
                    active.start.elapsed().as_millis() as f64,
                    discarded_echo,
                )
            };
            if let Some(echo) = discarded_echo {
                // Drop the failed attempt's echoed error frame from the live
                // replay buffer so reconnecting clients never see a ghost bubble.
                host.hub.clear_replay(id);
                if failure_detail.trim().is_empty()
                    || failure_detail.contains("exited with code")
                    || failure_detail.contains("exited before completing the turn")
                {
                    failure_detail = echo.clone();
                    if let chat_turn_host::Outcome::Failed(err) = &mut attempt_result.outcome {
                        *err = echo;
                    }
                }
            }
            if cancelled_by_user {
                break Ok(attempt_result);
            }
            let active_cli_canonical =
                multicc_core::cli_capability::name_of(&js::js_to_string(&active_cli).to_string_lossy());
            let safe_msg = api_contract::sanitize(
                &V::from(failure_detail.as_str()),
                &JsString::from("chat_provider_error"),
            );
            let now = auth_runtime::now_ms();
            let decision = frames::classify_provider_error(
                &active_cli,
                &V::String(safe_msg),
                failure_code.as_deref(),
                fence,
                elapsed_ms,
                now,
            );
            let safety = multicc_core::auto_provider_policy::failover_safety_of(&json!({
                "decision": js::to_serde(&decision),
                "attempt": {
                    "replayFence": fence,
                    "visibleOutputObserved": fence == "visible_output",
                    "toolIntentObserved": fence == "tool_intent",
                    "sideEffectObserved": fence == "tool_intent",
                }
            }));
            if active_cli_canonical == "opencode" {
                if let Some(limit_info) =
                    cli_runner::opencode_log::rate_limit_info_from_error(&failure_detail, now)
                {
                    let info_js = js::from_serde(&limit_info);
                    let normalized =
                        multicc_core::quota_bar_view::normalize_window(&info_js, now);
                    let bar = multicc_core::quota_bar_view::window_bar(&normalized, now);
                    let limit_evt = V::object(vec![
                        ("type", V::from("rate_limit_event")),
                        ("sessionId", V::from(id)),
                        ("rate_limit_info", info_js),
                        ("bar", bar),
                    ]);
                    host.publish(id, limit_evt, true);
                }
            }
            let prev_provider_name = active_provider_name.clone();
            if !proxy_fault_flag
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::Acquire))
                && !active_provider_id.is_empty()
                && !multicc_core::api_error_policy::is_session_id_in_use(&failure_detail)
            {
                let cat = decision
                    .get("error")
                    .and_then(|e| optional_text(e, "category"));
                let http_status = decision
                    .get("error")
                    .and_then(|e| e.get("httpStatus"))
                    .and_then(|v| match v {
                        V::Number(n) if n.is_finite() && *n > 0.0 => Some(*n as u16),
                        _ => None,
                    });
                multicc_core::route_health::record_failure(
                    Some(&app.data_root),
                    &multicc_core::route_health::FaultReport {
                        cli: active_cli_canonical.clone(),
                        provider_id: active_provider_id.clone(),
                        provider_name: (!active_provider_name.is_empty())
                            .then_some(active_provider_name),
                        model: active_model,
                        http_status,
                        category: cat,
                        code: failure_code.clone(),
                        message: (!failure_detail.is_empty()).then_some(failure_detail.clone()),
                        ..Default::default()
                    },
                    now,
                );
            }
            if fence != "none" {
                break Ok(attempt_result);
            }

            // Recovery A: Claude launched with `--session-id` when the transcript
            // already exists on disk -> flip `native_started = true` and retry once
            // with `--resume` on the exact same provider without penalizing route health.
            if is_claude_runner
                && was_claude_fresh
                && !retried_session_resume
                && multicc_core::api_error_policy::is_session_id_in_use(&failure_detail)
            {
                retried_session_resume = true;
                let (mut next_options, next_relay, next_contract) = {
                    let mut state = session.lock().await;
                    state.native_started = true;
                    let mut options = launch::launch_options(&state);
                    if let Some(role) = launched.role_prompt.as_ref() {
                        options.launch.system_prompt_append = launch::compose_claude_system_prompt(
                            Some(role),
                            prompt_assembly::is_system_session(&state.stored.record),
                        );
                    }
                    let next_contract = Some(launch::resident_contract(
                        &options,
                        current_provider.as_ref(),
                    ));
                    let next_relay = current_provider
                        .as_ref()
                        .and_then(|p| p.cli_relay(app.public_port()));
                    let (tx, rx) = oneshot::channel();
                    if let Some(active) = state.active.as_mut().filter(|a| a.id == turn_id) {
                        active.error = None;
                        active.observed_roles = usage::ObservedRoles::default();
                        active.cancel = Some(tx);
                    }
                    current_cancelled = rx;
                    (options, next_relay, next_contract)
                };
                let next_proxy = match (current_provider.clone(), &next_relay) {
                    (Some(provider), Some(_)) => {
                        provider.apply_claude_model(&mut next_options.launch);
                        None
                    }
                    (Some(provider), None) => match provider.open(&mut next_options.launch, id).await
                    {
                        Ok(proxy) => Some(proxy),
                        Err(_) => break Ok(attempt_result),
                    },
                    (None, _) => {
                        let explicit_official = optional_text(&active_record, "provider").as_deref()
                            == Some("claude-official");
                        launch::apply_claude_settings_override(
                            &app.data_root,
                            id,
                            &mut next_options.launch,
                            explicit_official,
                        );
                        None
                    }
                };
                current_runner = TurnRunner::Claude(Box::new(next_options));
                current_relay = next_relay;
                current_proxy = next_proxy;
                current_contract = next_contract;
                continue;
            }

            // Recovery B: In-turn provider failover (same-CLI first, then cross-CLI when
            // `providerSelection.cliSwitch` is enabled) when replay-safety gates allow.
            if attempt_no >= max_failover_attempts || safety["ok"] != true {
                break Ok(attempt_result);
            }
            if !active_provider_id.is_empty()
                && !attempted_provider_ids.iter().any(|p| p == &active_provider_id)
            {
                attempted_provider_ids.push(active_provider_id);
            }
            let next_provider = match provider::Provider::load_with_attempted(
                app,
                &active_record,
                Some(prompt),
                &attempted_provider_ids,
            )
            .await
            {
                Ok(provider) => provider,
                Err(_) => {
                    if !attempted_clis.iter().any(|c| c == &active_cli_canonical) {
                        attempted_clis.push(active_cli_canonical.clone());
                    }
                    let mut switched_provider: Option<Option<provider::Provider>> = None;
                    while let Some((target_cli, _target_pid, target_model)) =
                        provider::next_cross_cli_candidate(
                            &app.data_root,
                            &active_record,
                            &attempted_provider_ids,
                            &attempted_clis,
                        )
                    {
                        let Ok(Some(updated_record)) = apply_auto_cross_cli_switch_record(
                            app,
                            id,
                            &target_cli,
                            target_model.as_deref(),
                        )
                        .await
                        else {
                            attempted_clis.push(target_cli);
                            continue;
                        };
                        {
                            let mut state = session.lock().await;
                            lifecycle::refresh_live(&mut state, updated_record.clone(), None).await;
                        }
                        if let Some(handoff) = history::pending_checkpoint(&updated_record) {
                            if let Ok(checkpoint) =
                                multicc_core::cli_switch::render_handoff_prompt(Some(handoff))
                            {
                                provider_prompt = std::borrow::Cow::Owned(format!(
                                    "{}{}",
                                    checkpoint.as_str_lossy(),
                                    base_provider_prompt
                                ));
                            }
                        }
                        active_record = updated_record.clone();
                        launched.record = updated_record;
                        match provider::Provider::load_with_attempted(
                            app,
                            &active_record,
                            Some(prompt),
                            &attempted_provider_ids,
                        )
                        .await
                        {
                            Ok(provider) => {
                                switched_provider = Some(provider);
                                break;
                            }
                            Err(_) => {
                                attempted_clis.push(target_cli);
                            }
                        }
                    }
                    let Some(provider) = switched_provider else {
                        break Ok(attempt_result);
                    };
                    provider
                }
            };
            let next_attempt_no = attempt_no + 1;
            let next_route = match host.route_attempt(
                turn_id_ref,
                next_attempt_no,
                &active_record,
                next_provider.as_ref(),
            ) {
                Ok(route) => route,
                Err(_) => break Ok(attempt_result),
            };
            let next_attempt_id = store::text(&next_route.scope, "routeAttemptId");
            let next_relay = next_provider
                .as_ref()
                .and_then(|p| p.cli_relay(app.public_port()));

            if store::is_claude(&active_record) {
                // Probe disk transcript before launching the failover Claude process:
                // attempt 1 may have already created `<native_id>.jsonl` before the
                // upstream API failed, so attempt 2 must use `--resume` if present.
                let probe_needed = {
                    let state = session.lock().await;
                    !state.native_started && !state.stored.native_id.is_empty()
                };
                if probe_needed {
                    let native_id = session.lock().await.stored.native_id.clone();
                    let exists = tokio::task::spawn_blocking(move || {
                        multicc_core::missing_resume_recovery::has_native_transcript(&native_id)
                    })
                    .await
                    .unwrap_or(false);
                    if exists {
                        session.lock().await.native_started = true;
                    }
                }
                let (mut next_options, next_contract) = {
                    let state = session.lock().await;
                    let mut options = launch::launch_options(&state);
                    if let Some(role) = launched.role_prompt.as_ref() {
                        options.launch.system_prompt_append = launch::compose_claude_system_prompt(
                            Some(role),
                            prompt_assembly::is_system_session(&state.stored.record),
                        );
                    }
                    let contract = Some(launch::resident_contract(
                        &options,
                        next_provider.as_ref(),
                    ));
                    (options, contract)
                };
                let next_proxy = match (next_provider.clone(), &next_relay) {
                    (Some(provider), Some(_)) => {
                        provider.apply_claude_model(&mut next_options.launch);
                        None
                    }
                    (Some(provider), None) => match provider.open(&mut next_options.launch, id).await
                    {
                        Ok(proxy) => Some(proxy),
                        Err(_) => break Ok(attempt_result),
                    },
                    (None, _) => {
                        let explicit_official = optional_text(&active_record, "provider").as_deref()
                            == Some("claude-official");
                        launch::apply_claude_settings_override(
                            &app.data_root,
                            id,
                            &mut next_options.launch,
                            explicit_official,
                        );
                        None
                    }
                };
                current_runner = TurnRunner::Claude(Box::new(next_options));
                current_proxy = next_proxy;
                current_contract = next_contract;
            } else if store::is_codex(&active_record) {
                let mut next_options = {
                    let state = session.lock().await;
                    let thread = &state.stored.native_id;
                    codex::Launch {
                        cwd: state.stored.cwd.clone(),
                        home: app.home_dir.clone(),
                        thread: (!thread.is_empty()).then(|| thread.clone()),
                        model: optional_text(&state.stored.record, "model"),
                        effort: optional_text(&state.stored.record, "effort"),
                        proxy: None,
                        artifact_env: Vec::new(),
                    }
                };
                let next_proxy = match (next_provider.clone(), &next_relay) {
                    (Some(provider), Some(_)) => {
                        next_options.model = provider.model.clone();
                        None
                    }
                    (Some(provider), None) => {
                        let Ok(home) = codex::managed_home(&app.home_dir, id).await else {
                            break Ok(attempt_result);
                        };
                        next_options.model = provider.model.clone();
                        let subagent_model =
                            provider.subagent.as_deref().map(|sub| sub.model.clone());
                        let Ok((proxy, endpoint, token)) = provider.start_proxy(id).await else {
                            break Ok(attempt_result);
                        };
                        next_options.proxy = Some(codex::Managed {
                            home,
                            endpoint,
                            token,
                            subagent_model,
                        });
                        Some(proxy)
                    }
                    (None, _) => None,
                };
                let home = app.home_dir.clone();
                let effort = next_options.effort.clone();
                let model = next_options.model.clone();
                let cli = "codex";
                if let Ok(resolved_effort) = shell::blocking(move || {
                    Ok(launch::codex_effort(
                        cli,
                        &home,
                        effort.as_deref(),
                        model.as_deref(),
                    ))
                })
                .await
                {
                    next_options.effort = resolved_effort;
                }
                current_runner = TurnRunner::Codex(Box::new(next_options));
                current_proxy = next_proxy;
                current_contract = None;
            } else {
                let mut next_options = {
                    let state = session.lock().await;
                    let cli = multicc_core::cli_capability::name_of(&store::cli(&state.stored.record));
                    let native_id =
                        (!state.stored.native_id.is_empty()).then(|| state.stored.native_id.clone());
                    let is_first_turn = !state.native_started || native_id.is_none();
                    let role = launched
                        .role_prompt
                        .clone()
                        .or_else(|| optional_text(&state.stored.record, "rolePrompt"));
                    let role_prompt = if prompt_assembly::uses_native_append_system_prompt(&cli) {
                        prompt_assembly::assemble_channel_prompts(
                            &cli,
                            is_first_turn,
                            role.as_deref(),
                            prompt_assembly::is_system_session(&state.stored.record),
                        )
                        .system_prompt_append
                    } else {
                        role
                    };
                    let cli_account_id = state
                        .stored
                        .record
                        .get("cliAccounts")
                        .and_then(|accounts| optional_text(accounts, &cli));
                    cli_runner::Launch {
                        cli,
                        cwd: state.stored.cwd.clone(),
                        home: app.home_dir.clone(),
                        data_root: app.data_root.clone(),
                        native_id,
                        is_first_turn,
                        model: optional_text(&state.stored.record, "model"),
                        effort: optional_text(&state.stored.record, "effort"),
                        agent: optional_text(&state.stored.record, "agent"),
                        role_prompt,
                        cli_account_id,
                        vendor_env: Vec::new(),
                        redactions: Vec::new(),
                        artifact_env: Vec::new(),
                    }
                };
                if let Some(provider) = next_provider.as_ref() {
                    if let Some(model) = provider.model.clone() {
                        next_options.model = Some(model);
                    }
                    next_options.vendor_env = provider.vendor_env.clone();
                    next_options.redactions = provider.vendor_redactions.clone();
                }
                current_runner = TurnRunner::Cli(Box::new(next_options));
                current_proxy = None;
                current_contract = None;
            }

            let switch_reason_code = safety["reason"]
                .as_str()
                .unwrap_or("provider_failover");
            let mut switched = next_route.event(id, "switched", "none");
            quota_guard::set(&mut switched, "reasonCode", V::from(switch_reason_code));
            let switch_auto_route = if next_attempt_no >= 2 {
                next_provider.as_ref().and_then(|next_p| {
                    let next_meta_routing = next_p.smart_route.as_ref().map(|m| &m.routing);
                    let switch_routing = json!({
                        "source": "smart_switch",
                        "evaluatorSource": "failover",
                        "evaluatorModel": next_meta_routing
                            .and_then(|r| r.get("evaluatorModel"))
                            .cloned()
                            .unwrap_or(Value::Null),
                        "tier": next_meta_routing
                            .and_then(|r| r.get("tier"))
                            .cloned()
                            .unwrap_or(Value::Null),
                        "tierLabel": next_meta_routing
                            .and_then(|r| r.get("tierLabel"))
                            .cloned()
                            .unwrap_or(Value::Null),
                        "evalReason": next_meta_routing
                            .and_then(|r| r.get("evalReason"))
                            .cloned()
                            .unwrap_or(Value::Null),
                        "fallbackReason": next_meta_routing
                            .and_then(|r| r.get("fallbackReason"))
                            .cloned()
                            .unwrap_or(Value::Null),
                        "reasonCode": switch_reason_code,
                        "prevProviderName": (!prev_provider_name.is_empty())
                            .then_some(prev_provider_name.as_str()),
                        "latencyMs": next_meta_routing
                            .and_then(|r| r.get("latencyMs"))
                            .cloned()
                            .unwrap_or(Value::Null),
                        "cacheLocked": false,
                    });
                    next_p.auto_route_payload("switched", Some(switch_routing))
                })
            } else {
                None
            };
            {
                let mut state = session.lock().await;
                let (tx, rx) = oneshot::channel();
                let mut active_task_id = None;
                let mut is_active_turn = false;
                if let Some(active) = state.active.as_mut().filter(|a| a.id == turn_id) {
                    active.route = next_route;
                    active.error = None;
                    active.observed_roles = usage::ObservedRoles::default();
                    active.cancel = Some(tx);
                    active_task_id = active.task.clone();
                    is_active_turn = true;
                    host.publish(id, active.attribute(switched), false);
                }
                if is_active_turn {
                    if let Some((payload, content)) = switch_auto_route {
                        let note_client_msg_id =
                            format!("auto-route-{turn_id}-{next_attempt_no}");
                        let (note_row, auto_route_frame) = build_auto_route_artifacts(
                            &turn_id,
                            &note_client_msg_id,
                            active_task_id.as_deref(),
                            payload,
                            content,
                        );
                        if let Err(error) = save_row(&mut state.stored, note_row).await {
                            eprintln!(
                                "[multicc-gateway] unable to persist switched auto_route note ({id}): {error}"
                            );
                        } else {
                            let app_refresh = app.clone();
                            tokio::spawn(async move {
                                let _ = crate::app::air_routes::native::refresh_after_write(
                                    &app_refresh,
                                )
                                .await;
                            });
                        }
                        if let Some(active) = state.active.as_ref().filter(|a| a.id == turn_id) {
                            host.publish(id, active.attribute(auto_route_frame), false);
                        }
                    }
                }
                current_cancelled = rx;
            }
            attempt_no = next_attempt_no;
            launched.attempt_id = next_attempt_id;
            current_provider = next_provider;
            current_relay = next_relay;
        }
    }
    .await;
    {
        let mut state = session.lock().await;
        if let Some(active) = state.active.as_mut().filter(|active| active.id == turn_id) {
            drop(active.router_lease.take());
        }
    }
    drop(launched.provider_proxy);
    let mut result = match execution {
        Ok(result) => result,
        Err(error) => chat_turn_host::RunResult {
            outcome: chat_turn_host::Outcome::Failed(error),
            // An existing resident cannot be assumed stopped when setup fails.
            writer_stopped: session.lock().await.resident_claude.is_none(),
        },
    };
    let mut parked = false;
    if let Some(mut resident) = parked_resident.take() {
        match turn_runtime::transition(
            app,
            id,
            &launched.record,
            json!({"action":"parkNativeWriter","turnId":turn_id}),
        )
        .await
        {
            Ok(()) => {
                session.lock().await.resident_claude = Some(resident);
                parked = true;
            }
            Err(error) => {
                result.writer_stopped = resident.lane.close(false).await;
                result.outcome = chat_turn_host::Outcome::Failed(error);
            }
        }
    }
    if !parked {
        if let Err(error) =
            turn_runtime::stop_proof(app, id, &launched.record, &turn_id, result.writer_stopped)
                .await
        {
            let spawned_for_direct = scheduled.is_none();
            {
                let mut state = session.lock().await;
                if let Some(active) = state.active.as_mut().filter(|active| active.id == turn_id) {
                    active.unverified_stop = true;
                    active.unverified_recovery = Some(UnverifiedRecovery {
                        outcome: result.outcome,
                        prior_guard: prior_guard.clone(),
                        attempt_id: launched.attempt_id.clone(),
                        shell: scheduled
                            .map(|(writer, delivery)| (writer.clone(), delivery.clone())),
                    });
                }
            }
            turn_runtime::publish_unverified(app, id, &error);
            if spawned_for_direct {
                spawn_unverified_reconciler(
                    Arc::clone(app),
                    id.to_owned(),
                    Arc::clone(session),
                    turn_id.clone(),
                );
            }
            return TurnEnd {
                id: launched.turn_id,
                attempt: launched.attempt_id,
                phase: "failed",
                awaiting: None,
                text: String::new(),
                stopped: false,
                parked: false,
                usage_durable: false,
                unattended: None,
            };
        }
    }
    let usage_durable = matches!(&result.outcome, chat_turn_host::Outcome::Result(event) if event["usage"].is_object());
    let (phase, awaiting, text, unattended) =
        finish(app, id, session, &turn_id, result.outcome).await;
    let finalized = !session
        .lock()
        .await
        .active
        .as_ref()
        .is_some_and(|active| active.id == turn_id);
    if finalized && !parked {
        turn_runtime::remove_guard(app, &turn_id).await;
        if let Some(guard) = prior_guard.as_deref().filter(|guard| *guard != turn_id) {
            turn_runtime::remove_guard(app, guard).await;
        }
    }
    if finalized && phase == "succeeded" && awaiting.is_none() {
        app.session_merge.invalidate(id);
        crate::app::session_git::auto_commit::spawn_after_turn(Arc::clone(app), id.to_owned());
    }
    let end = TurnEnd {
        id: launched.turn_id,
        attempt: launched.attempt_id,
        phase,
        awaiting,
        text,
        stopped: finalized && !parked,
        parked: finalized && parked,
        usage_durable: usage_durable && phase == "succeeded",
        unattended,
    };
    if end.parked {
        if let Some(resident) = session.lock().await.resident_claude.as_mut() {
            resident.last_end = Some(end.clone());
        }
    }
    end
}

async fn remember_codex_thread(
    app: &App,
    id: &str,
    session: &Mutex<Session>,
    turn_id: &str,
    thread: String,
) -> Result<(), String> {
    let mut state = session.lock().await;
    if !state.active.as_ref().is_some_and(|turn| turn.id == turn_id) {
        return Err("Codex thread arrived after its turn closed".into());
    }
    if state.stored.native_id != thread {
        let _records = app.native_chat.records.lock().await;
        let owner = app.session_records()?;
        let id = id.to_owned();
        let record = shell::blocking(move || {
            store::update_record(&owner, &id, |record| {
                quota_guard::set(record, "cliSessionId", V::from(thread));
            })
        })
        .await?;
        lifecycle::refresh_live(&mut state, record, None).await;
    }
    state.native_started = true;
    Ok(())
}

#[derive(Clone)]
struct TurnEnd {
    id: String,
    attempt: String,
    phase: &'static str,
    awaiting: Option<String>,
    text: String,
    stopped: bool,
    parked: bool,
    usage_durable: bool,
    unattended: Option<Value>,
}

impl TurnEnd {
    async fn report_unattended(&self, app: &Arc<App>, id: &str) {
        let Some(facts) = self
            .unattended
            .clone()
            .filter(|_| self.stopped || self.parked)
        else {
            return;
        };
        report_unattended(app, id, facts).await;
    }
}

async fn report_unattended(app: &Arc<App>, id: &str, facts: Value) {
    let result = async {
        let records = app.session_records()?;
        crate::app::unattended_runtime::turn_ended(app, &records, id, facts).await
    }
    .await;
    if let Err(error) = result {
        eprintln!("[multicc-gateway] unattended turn settlement failed ({id}): {error}");
    }
}

fn new_id(prefix: &str) -> Result<String, (&'static str, String)> {
    random_id::prefixed_id(prefix).map_err(|error| ("internal_error", error.to_string()))
}

fn build_auto_route_artifacts(
    turn_id: &str,
    note_client_msg_id: &str,
    task_id: Option<&str>,
    payload: Value,
    content: String,
) -> (V, V) {
    let now = auth_runtime::now_ms();
    let msg_id = new_id("m").unwrap_or_else(|_| format!("m-{note_client_msg_id}"));
    let mut row = json!({
        "id": msg_id,
        "role": "system",
        "kind": "auto_route",
        "content": content,
        "ts": now,
        "turnId": turn_id,
        "clientMsgId": note_client_msg_id,
        "autoRoute": payload,
    });
    if let Some(task) = task_id {
        row["taskId"] = json!(task);
    }
    let mut frame = payload;
    if let Some(obj) = frame.as_object_mut() {
        obj.insert("type".into(), json!("provider_auto_route"));
        obj.insert("version".into(), json!(1));
        obj.insert("mode".into(), json!("auto"));
        obj.insert("turnId".into(), json!(turn_id));
        obj.insert("noteClientMsgId".into(), json!(note_client_msg_id));
    }
    (value(row), value(frame))
}

async fn save_row(stored: &mut Stored, row: V) -> Result<(), String> {
    let mut messages = std::mem::take(&mut stored.messages);
    let path: PathBuf = stored.history_path.clone();
    messages.push(row);
    let (mut messages, saved) = tokio::task::spawn_blocking(move || {
        let saved = store::write_history(&path, &mut messages);
        (messages, saved)
    })
    .await
    .map_err(|error| error.to_string())?;
    use multicc_core::state_file::WriteStage;
    if saved.as_ref().is_err_and(|failure| {
        !matches!(
            failure.stage,
            WriteStage::ChmodTarget | WriteStage::OpenDirectory | WriteStage::FsyncDirectory
        )
    }) {
        messages.pop();
    }
    stored.messages = messages;
    saved.map_err(|failure| format!("{:?}: {}", failure.stage, failure.error))
}

fn property(row: &V, field: &str) -> V {
    row.get(field).cloned().unwrap_or(V::Undefined)
}

fn metadata(row: &V) -> V {
    let client = row.get("clientMsgId").cloned().unwrap_or(V::Null);
    let mut props = vec![
        ("type", V::from("chat_msg_meta")),
        ("id", property(row, "id")),
        ("role", property(row, "role")),
        ("ts", property(row, "ts")),
        ("clientMsgId", client),
    ];
    if is_role(row, "user") {
        let mut committed = vec![
            ("id", property(row, "id")),
            ("role", V::from("user")),
            ("content", property(row, "content")),
            ("ts", property(row, "ts")),
        ];
        for field in ["clientMsgId", "turnId", "taskId", "taskShortCode"] {
            if let Some(V::String(text)) = row.get(field) {
                committed.push((field, V::String(text.truncate_units(160))));
            }
        }
        props.push(("message", V::object(committed)));
    }
    if let Some(task) = row.get("taskId") {
        props.push(("taskId", task.clone()));
    }
    V::object(props)
}

impl Active {
    fn attribute(&self, mut frame: V) -> V {
        if let Some(task) = self.task.as_deref() {
            quota_guard::set(&mut frame, "taskId", V::from(task));
        }
        frame
    }

    fn attempt_frame(&self, frame: V) -> V {
        self.attribute(self.route.tag(frame))
    }

    fn timeline_frame(&self) -> Option<V> {
        let snapshot = self.timeline.as_ref()?.snapshot(auth_runtime::now_ms())?;
        let spans = snapshot
            .spans
            .iter()
            .map(|span| json!({"k":span.k.as_str(),"s":span.s,"e":span.e}))
            .collect::<Vec<_>>();
        Some(value(json!({"origin":snapshot.origin,"spans":spans})))
    }
}

async fn observe(host: &Host, id: &str, session: &Mutex<Session>, turn_id: &str, mut event: Value) {
    let mut state = session.lock().await;
    let Some(turn) = state
        .active
        .as_mut()
        .filter(|turn| turn.id == turn_id && turn.cancel.is_some())
    else {
        return;
    };
    let now = auth_runtime::now_ms();
    if let Some(timeline) = &mut turn.timeline {
        timeline.observe_claude_assistant_blocks(&event, now);
        timeline.observe_claude_json(&event, now);
    }
    let live_progress = turn.live_trace.observe(&event, now);
    if event["type"].as_str() == Some("command_output") {
        if let Some(progress) = live_progress {
            host.publish(id, turn.attempt_frame(value(progress)), false);
        }
        return;
    }
    match event["type"].as_str() {
        Some("system") if event["subtype"] == "init" => return,
        Some("assistant") => {
            let is_error = event["is_api_error_message"] == true
                || event["isApiErrorMessage"] == true
                || (event["error"].is_string() && event["message"]["model"] == "<synthetic>");
            if !is_error && store::text(&turn.route.scope, "cli").starts_with("claude") {
                turn.observed_roles.observe(&event);
            }
            let Some(blocks) = event["message"]["content"].as_array_mut() else {
                return;
            };
            if is_error {
                turn.error = Some(
                    blocks
                        .iter()
                        .filter_map(|block| block["text"].as_str())
                        .collect::<String>(),
                );
                return;
            }
            let mut saw_output = false;
            let mut saw_text = false;
            for block in blocks.iter() {
                match block["type"].as_str() {
                    Some("text") => {
                        let chunk = block["text"].as_str().unwrap_or("");
                        if !chunk.is_empty() {
                            saw_output = true;
                            saw_text = true;
                        }
                        append_text(&mut turn.content, chunk)
                    }
                    Some("tool_use") => {
                        saw_output = true;
                        let block_id = block["id"].as_str().unwrap_or("");
                        if let Some(existing) = (!block_id.is_empty())
                            .then(|| {
                                turn.tools
                                    .iter_mut()
                                    .find(|entry| entry["id"].as_str() == Some(block_id))
                            })
                            .flatten()
                        {
                            let old_bytes = existing.to_string().len();
                            let mut updated = existing.clone();
                            updated["input"] = block["input"].clone();
                            let new_bytes = updated.to_string().len();
                            let base_bytes = turn.tools_bytes.saturating_sub(old_bytes);
                            if new_bytes <= MAX_OUTPUT_BYTES.saturating_sub(base_bytes) {
                                turn.tools_bytes = base_bytes + new_bytes;
                                *existing = updated;
                            }
                        } else if turn.tools.len() < 128 {
                            let tool = json!({"name":block["name"],"input":block["input"],"id":block["id"],"startedAt":auth_runtime::now_ms()});
                            let bytes = tool.to_string().len();
                            if bytes <= MAX_OUTPUT_BYTES.saturating_sub(turn.tools_bytes) {
                                turn.tools_bytes += bytes;
                                turn.tools.push(tool);
                            }
                        }
                    }
                    _ => {}
                }
            }
            if saw_output {
                turn.error = None;
            }
            if !saw_text && !turn.delta.is_empty() {
                let delta = std::mem::take(&mut turn.delta);
                append_text(&mut turn.content, &delta);
            } else {
                turn.delta.clear();
            }
            blocks.retain(|block| block["type"] != "text");
            if !turn.content.is_empty() {
                blocks.insert(0, json!({"type":"text","text":turn.content}));
            }
            event["message"]["textSnapshot"] = Value::Bool(true);
        }
        Some("stream_event") => {
            if store::text(&turn.route.scope, "cli").starts_with("claude") {
                turn.observed_roles.observe_stream_event(&event);
            }
            if event["event"]["delta"]["type"] == "text_delta" {
                let delta_text = event["event"]["delta"]["text"].as_str().unwrap_or("");
                if !delta_text.is_empty() {
                    turn.error = None;
                }
                let previous = turn.delta.len();
                append_text(&mut turn.delta, delta_text);
                if let Some(progress) = &turn.remote_progress {
                    progress.text_delta(turn_id, &turn.delta[previous..]);
                }
            }
        }
        Some("user") => {
            if let Some(blocks) = event["message"]["content"].as_array() {
                for block in blocks {
                    if block["type"].as_str() != Some("tool_result") {
                        continue;
                    }
                    let Some(tool_id) = block["tool_use_id"].as_str().filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    if let Some(existing) = turn
                        .tools
                        .iter_mut()
                        .find(|entry| entry["id"].as_str() == Some(tool_id))
                    {
                        existing["endedAt"] = json!(now);
                        existing["is_error"] = Value::Bool(block["is_error"] == true);
                        let text = match &block["content"] {
                            Value::String(s) => s.clone(),
                            Value::Array(items) => items
                                .iter()
                                .filter_map(|item| item["text"].as_str())
                                .collect::<Vec<_>>()
                                .join("\n"),
                            other if !other.is_null() => other.to_string(),
                            _ => String::new(),
                        };
                        let mut preview = text;
                        if preview.len() > 2048 {
                            let mut end = 2048;
                            while !preview.is_char_boundary(end) {
                                end -= 1;
                            }
                            preview.truncate(end);
                        }
                        if existing.get("result").is_none()
                            && preview.len() <= MAX_OUTPUT_BYTES.saturating_sub(turn.tools_bytes)
                        {
                            turn.tools_bytes += preview.len();
                            existing["result"] = Value::String(preview);
                        }
                    }
                }
            }
        }
        Some(_) => {}
        None => return,
    }
    host.publish(id, turn.attempt_frame(value(event)), true);
    if let Some(progress) = live_progress {
        host.publish(id, turn.attempt_frame(value(progress)), false);
    }
}

fn append_text(text: &mut String, extra: &str) {
    let mut end = extra.len().min(MAX_OUTPUT_BYTES.saturating_sub(text.len()));
    while !extra.is_char_boundary(end) {
        end -= 1;
    }
    text.push_str(&extra[..end]);
}

async fn finish(
    app: &Arc<App>,
    id: &str,
    session: &Mutex<Session>,
    turn_id: &str,
    outcome: chat_turn_host::Outcome,
) -> (&'static str, Option<String>, String, Option<Value>) {
    use chat_turn_host::Outcome;
    let host = &app.native_chat;
    let mut state = session.lock().await;
    if !state.active.as_ref().is_some_and(|turn| turn.id == turn_id) {
        return ("failed", None, String::new(), None);
    }
    state.last_activity = Some(auth_runtime::now_ms() as u64);
    let mut turn = state.active.take().expect("owned turn");
    let codex = store::is_codex(&state.stored.record);
    let outcome = if turn.cancel.is_none() && !matches!(outcome, Outcome::WaitingForUser) {
        Outcome::Cancelled
    } else {
        outcome
    };
    let is_success_result = matches!(
        &outcome,
        Outcome::Result(event) if chat_turn_host::completed_result(event) && turn.error.is_none()
    );
    if store::is_claude(&state.stored.record) && !state.native_started && !is_success_result {
        let native_id = state.stored.native_id.clone();
        if !native_id.is_empty() {
            state.native_started = tokio::task::spawn_blocking(move || {
                multicc_core::missing_resume_recovery::has_native_transcript(&native_id)
            })
            .await
            .unwrap_or(false);
        }
    }
    let mut content = std::mem::take(&mut turn.content);
    append_text(&mut content, &turn.delta);
    let fence = if !turn.tools.is_empty() {
        "tool_intent"
    } else if !content.is_empty() {
        "visible_output"
    } else {
        "none"
    };
    let mut api_error = V::Null;
    let mut durable = true;
    let mut completed_context_usage: Option<multicc_core::auto_context_rollover::LastContextUsage> =
        None;
    let mut completed_ledger_update: Option<(
        Option<multicc_core::prompt_ledger::ThreadPromptLedger>,
        bool,
    )> = None;
    let phase = match outcome {
        Outcome::Result(event)
            if chat_turn_host::completed_result(&event) && turn.error.is_none() =>
        {
            state.native_started = true;
            let rescued_result_text = if content.is_empty() {
                append_text(&mut content, event["result"].as_str().unwrap_or(""));
                !content.is_empty()
            } else {
                false
            };
            if rescued_result_text {
                host.publish(
                    id,
                    turn.attempt_frame(value(json!({
                        "type": "assistant",
                        "message": {
                            "content": [{"type": "text", "text": &content}],
                            "textSnapshot": true
                        }
                    }))),
                    false,
                );
            }
            let cost = event
                .get("total_cost_usd")
                .and_then(Value::as_f64)
                .map_or(if codex { V::Null } else { V::Undefined }, V::Number);
            let raw_usage = event.get("usage").cloned().unwrap_or_else(|| json!({}));
            let (event_usage, cumulative, epoch) = (raw_usage, V::Undefined, V::Undefined);
            let usage = js::from_serde(&event_usage);
            let has_agent_tool = turn
                .tools
                .iter()
                .any(|tool| matches!(tool["name"].as_str(), Some("Agent" | "Task" | "Workflow")));
            let previous_message = state
                .stored
                .messages
                .last()
                .and_then(|row| row.get("id"))
                .cloned();
            match save_assistant(
                host,
                id,
                &mut state,
                &mut turn,
                content.clone(),
                AssistantEnd::Completed(&cost, &usage),
                (&cumulative, &epoch),
            )
            .await
            {
                Ok(()) => {
                    if state.stored.messages.last().and_then(|row| row.get("id"))
                        != previous_message.as_ref()
                    {
                        if codex {
                            publish_codex_usage(app, id, &mut state, &turn, &event_usage).await;
                        }
                        publish_role_usage(app, id, &turn, &event_usage, has_agent_tool).await;
                        if let Err(error) = history::consume_rotation(app, id, &mut state).await {
                            eprintln!("[multicc-gateway] context checkpoint consumption failed ({id}): {error}");
                        }
                    }
                    let active_cli = store::cli(&state.stored.record);
                    let active_thread_id = state.stored.native_id.clone();
                    let now_done = auth_runtime::now_ms() as i64;
                    completed_context_usage = prompt_assembly::extract_last_context_usage(
                        &active_cli,
                        &active_thread_id,
                        now_done,
                        &turn.observed_roles,
                        &event_usage,
                        optional_text(&state.stored.record, "model").as_deref(),
                    );
                    completed_ledger_update = Some(prompt_assembly::finalize_turn_ledger(
                        &state.stored.record,
                        &active_cli,
                        &active_thread_id,
                        turn.pending_ledger.as_ref(),
                        completed_context_usage.as_ref(),
                    ));
                    let count = state
                        .stored
                        .messages
                        .iter()
                        .filter(|message| is_role(message, "assistant"))
                        .count();
                    let mut result = V::object(vec![
                        ("type", V::from("result")),
                        ("total_cost_usd", cost),
                        ("usage", usage),
                        (
                            "durationMs",
                            V::Number(turn.start.elapsed().as_millis() as f64),
                        ),
                        ("num_turns", V::Number(count as f64)),
                        ("modelAttribution", turn.route.model_attribution()),
                    ]);
                    if let Some(timeline) = turn.timeline_frame() {
                        quota_guard::set(&mut result, "timeline", timeline);
                    }
                    host.publish(id, turn.attempt_frame(result), false);
                    if store::is_claude(&state.stored.record) {
                        host.publish(id, turn.attempt_frame(value(event)), false);
                    }
                    "succeeded"
                }
                Err(error) => {
                    durable = false;
                    host.publish(id, error_frame("chat_result_not_durable", &error), false);
                    "failed"
                }
            }
        }
        Outcome::Result(event) => {
            let detail = turn
                .error
                .take()
                .or_else(|| {
                    event["errors"].as_array().map(|errors| {
                        errors
                            .iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                })
                .filter(|error| !error.is_empty())
                .or_else(|| event["result"].as_str().map(ToOwned::to_owned))
                .unwrap_or_else(|| {
                    format!(
                        "{} returned a failed result",
                        store::display_name(&store::cli(&state.stored.record))
                    )
                });
            if let Err(save_error) = save_assistant(
                host,
                id,
                &mut state,
                &mut turn,
                content.clone(),
                AssistantEnd::Failed,
                (&V::Undefined, &V::Undefined),
            )
            .await
            {
                durable = false;
                host.publish(
                    id,
                    error_frame("chat_result_not_durable", &save_error),
                    false,
                );
            }
            if turn.task.is_some() {
                let safe = api_contract::sanitize(
                    &V::from(detail.as_str()),
                    &JsString::from("chat_provider_error"),
                );
                host.publish(
                    id,
                    turn.attempt_frame(V::object(vec![
                        ("type", V::from("result")),
                        (
                            "subtype",
                            event["subtype"].as_str().map_or(V::Undefined, V::from),
                        ),
                        ("is_error", V::Bool(true)),
                        ("replayFence", V::from(fence)),
                        ("errors", V::Array(vec![V::String(safe)])),
                    ])),
                    false,
                );
            }
            api_error = frames::provider_failure(
                host,
                id,
                &turn,
                &detail,
                event["subtype"].as_str(),
                fence,
            );
            "failed"
        }
        Outcome::Failed(error) => {
            if let Err(save_error) = save_assistant(
                host,
                id,
                &mut state,
                &mut turn,
                content.clone(),
                AssistantEnd::Failed,
                (&V::Undefined, &V::Undefined),
            )
            .await
            {
                durable = false;
                host.publish(
                    id,
                    error_frame("chat_result_not_durable", &save_error),
                    false,
                );
            }
            api_error = frames::provider_failure(host, id, &turn, &error, None, fence);
            "failed"
        }
        Outcome::WaitingForUser | Outcome::Cancelled => {
            let waiting = matches!(outcome, Outcome::WaitingForUser);
            let assistant_end = if waiting {
                AssistantEnd::WaitingForUser
            } else {
                AssistantEnd::Cancelled
            };
            if let Err(error) = save_assistant(
                host,
                id,
                &mut state,
                &mut turn,
                content.clone(),
                assistant_end,
                (&V::Undefined, &V::Undefined),
            )
            .await
            {
                durable = false;
                host.publish(id, error_frame("chat_result_not_durable", &error), false);
            }
            if waiting {
                "waiting"
            } else {
                "released"
            }
        }
    };
    let root = app.data_root.clone();
    let session_id = id.to_owned();
    let record = state.stored.record.clone();
    let command = value(
        json!({"action":"finishNative","turnId":turn_id,"succeeded":matches!(phase, "succeeded" | "waiting"),
            "keepWriter": turn.delivery.is_some()}),
    );
    let scheduler = app.orchestration.clone();
    let question = shell::blocking(move || {
        let finished = question::transition(&scheduler, &session_id, &record, command)?;
        if finished.result["ok"] != true {
            return Err(finished.result.to_string());
        }
        question::read(&root, &session_id, &record)
    })
    .await;
    let (phase, awaiting) = match question {
        Ok(question) => {
            let awaiting = multicc_core::session_question::is_open(&question.pending)
                .then(|| optional_text(&question.pending, "requestId"))
                .flatten();
            (phase, awaiting)
        }
        Err(error) => {
            host.publish(
                id,
                error_frame("session_work_owner_unavailable", &error),
                false,
            );
            state.active = Some(turn);
            return ("failed", None, content, None);
        }
    };
    let is_system_session = matches!(
        store::text(&state.stored.record, "type").as_str(),
        "aux" | "gateway"
    );
    let had_api_error = state
        .stored
        .record
        .get("taskState")
        .is_some_and(|t| js::truthy_opt(t.get("apiError")));
    let prior_goal_empty = state
        .stored
        .record
        .get("taskState")
        .and_then(|t| optional_text(t, "goal"))
        .is_none_or(|g| g.trim().is_empty());
    let mut final_classify_state: Option<&'static str> = None;
    if !is_system_session || turn.task.is_some() || had_api_error {
        let session_id = id.to_owned();
        let turn_id = turn_id.to_owned();
        let task_opt = turn.task.clone();
        let persisted_error = api_error.clone();
        let auto_route = (phase == "succeeded")
            .then(|| provider::remembered_route(&state.stored.record, &turn.route))
            .flatten();
        let now_end = auth_runtime::now_ms();
        let classify_state = if awaiting.is_some() || phase == "waiting" {
            "W"
        } else if phase == "failed" || phase == "released" {
            "E"
        } else {
            "D"
        };
        final_classify_state = Some(classify_state);
        let run_state = if awaiting.is_some() || phase == "waiting" {
            "waiting"
        } else if phase == "failed" {
            "error"
        } else if phase == "released" {
            "idle"
        } else {
            "succeeded"
        };
        let prev_task_state = state
            .stored
            .record
            .get("taskState")
            .map(js::to_serde)
            .unwrap_or(Value::Null);
        let dir_id = optional_text(&state.stored.record, "dirId");
        let _records = host.records.lock().await;
        let updated = async {
            let owner = app.session_records()?;
            let task_for_record = task_opt.clone();
            let persisted_context_usage = completed_context_usage.clone();
            let persisted_ledger_update = completed_ledger_update.clone();
            shell::blocking(move || {
                store::update_record(&owner, &session_id, |record| {
                    let mut state = record
                        .get("taskState")
                        .filter(|state| matches!(state, V::Object(_)))
                        .cloned()
                        .unwrap_or_else(|| V::Object(Vec::new()));
                    let prev_classify = store::text(&state, "classifyState");
                    if let Some(task) = task_for_record {
                        quota_guard::set(&mut state, "taskId", V::from(task));
                    }
                    quota_guard::set(&mut state, "userInputSignalTurnId", V::from(turn_id));
                    quota_guard::set(&mut state, "apiError", persisted_error);
                    quota_guard::set(&mut state, "classifyState", V::from(classify_state));
                    if prev_classify != classify_state {
                        quota_guard::set(&mut state, "classifyUpdatedAt", V::Number(now_end));
                    }
                    quota_guard::set(&mut state, "goalState", V::Null);
                    quota_guard::set(&mut state, "phase", V::from("idle"));
                    quota_guard::set(&mut state, "runState", V::from(run_state));
                    quota_guard::set(&mut state, "endedAt", V::Number(now_end));
                    quota_guard::set(&mut state, "lastTurnEndedAt", V::Number(now_end));
                    if phase == "released" {
                        quota_guard::set(&mut state, "cancelledAt", V::Number(now_end));
                        quota_guard::set(&mut state, "cancelReason", V::from("user_cancelled"));
                    } else {
                        quota_guard::set(&mut state, "cancelledAt", V::Null);
                        quota_guard::set(&mut state, "cancelReason", V::Null);
                    }
                    quota_guard::set(record, "taskState", state);
                    if let Some(auto_route) = auto_route {
                        quota_guard::set(record, "autoProviderLastRoute", auto_route);
                    }
                    if let Some(context_usage) = persisted_context_usage {
                        quota_guard::set(
                            record,
                            "lastContextUsage",
                            js::from_serde(&json!(context_usage)),
                        );
                    }
                    if let Some((next_ledger, _compacted)) = persisted_ledger_update {
                        quota_guard::set(
                            record,
                            "nativePromptLedger",
                            next_ledger.map_or(V::Null, |ledger| js::from_serde(&json!(ledger))),
                        );
                    }
                })
            })
            .await
        }
        .await;
        drop(_records);
        match updated {
            Ok(record) => {
                let next_task_state = record
                    .get("taskState")
                    .map(js::to_serde)
                    .unwrap_or(Value::Null);
                lifecycle::refresh_live(&mut state, record, None).await;
                if had_api_error || frames::task_state(&state.stored).is_some() {
                    host.publish(
                        id,
                        turn.attribute(frames::task_state_payload(&state.stored)),
                        false,
                    );
                }
                let emitted = crate::app::standalone_events::emit_task_state_changes(
                    app,
                    id,
                    dir_id.as_deref(),
                    Some(&prev_task_state),
                    Some(&next_task_state),
                )
                .await;
                if emitted.iter().any(|kind| kind == "task.achieved") {
                    crate::app::memory_auto::enqueue_employee_distill(
                        Arc::clone(app),
                        id.to_owned(),
                    );
                    if let Some(tid) = next_task_state["taskId"].as_str().filter(|s| !s.is_empty())
                    {
                        let app_for_task = Arc::clone(app);
                        let sid = id.to_owned();
                        let tid = tid.to_owned();
                        let title = next_task_state["goal"]
                            .as_str()
                            .unwrap_or("")
                            .trim()
                            .to_owned();
                        tokio::spawn(async move {
                            let _ = crate::app::memory_auto::enqueue_task_memory_distill(
                                &app_for_task,
                                &sid,
                                &tid,
                                &title,
                            )
                            .await;
                        });
                    }
                }
            }
            Err(error) => {
                durable = false;
                host.publish(
                    id,
                    error_frame("chat_task_state_not_durable", &error),
                    false,
                );
            }
        }
        if let Some(task) = task_opt {
            let root = app.data_root.clone();
            if let Err(error) = shell::blocking(move || {
                let _ = first_tasks::sync_task_board_run_state(&root, &task, run_state, now_end)?;
                Ok(())
            })
            .await
            {
                eprintln!(
                    "[multicc-gateway] unable to sync task_board finish state ({id}): {error}"
                );
            }
        }
        let _ = crate::app::air_routes::native::refresh_after_write(app).await;
    }
    let route_phase = if phase == "waiting" {
        "released"
    } else {
        phase
    };
    let mut route_event = turn.route.event(id, route_phase, fence);
    quota_guard::set(
        &mut route_event,
        "errorCategory",
        api_error.get("category").cloned().unwrap_or(V::Null),
    );
    let reason = if phase == "waiting" {
        "user_input_required"
    } else {
        "finalize"
    };
    quota_guard::set(&mut route_event, "reasonCode", V::from(reason));
    host.publish(id, turn.attribute(route_event), false);

    let effective_phase = if awaiting.is_some() && phase == "succeeded" {
        "waiting"
    } else {
        phase
    };
    let effective_classify = match effective_phase {
        "waiting" => "W",
        "failed" | "released" => "E",
        _ => "D",
    };
    let goal = state
        .stored
        .record
        .get("taskState")
        .and_then(|task| optional_text(task, "goal"))
        .unwrap_or_default();
    let dir_id = optional_text(&state.stored.record, "dirId");
    let mut short_code = frames::task_short_code(&state.stored);
    if short_code.is_empty() {
        let task_for_code = turn.task.clone().or_else(|| {
            state
                .stored
                .record
                .get("taskState")
                .and_then(|task| optional_text(task, "taskId"))
        });
        if task_for_code.is_some() {
            let root = app.data_root.clone();
            short_code = shell::blocking(move || {
                lifecycle::task_short_code(&root, task_for_code.as_deref())
            })
            .await
            .unwrap_or_default();
        }
    }
    let error_notice = (effective_phase == "failed").then(|| {
        optional_text(&api_error, "userAction")
            .or_else(|| optional_text(&api_error, "rootCause"))
            .or_else(|| optional_text(&api_error, "reason"))
            .unwrap_or_else(|| "API 异常，未自动重试".to_owned())
    });
    let should_emit_notify =
        (!is_system_session || turn.task.is_some()) || (codex && phase != "failed");
    if should_emit_notify {
        let (notify_js, notify_json) = frames::notify_frame(
            effective_phase,
            &goal,
            Some(effective_classify),
            None,
            &short_code,
            error_notice.as_deref(),
        );
        host.publish(id, turn.attribute(notify_js), false);
        crate::app::workspace_stream::mirror_notify(app, dir_id.as_deref(), id, &notify_json).await;
    }

    let mut record = js::to_serde(&state.stored.record);
    record["id"] = json!(id);
    let unattended_active = record["unattended"]["status"] == "active";
    let has_assistant_text = !js::js_trim(&content).is_empty()
        || state.stored.messages.iter().any(|row| {
            is_role(row, "assistant") && !js::js_trim(&store::text(row, "content")).is_empty()
        });
    let held = match effective_phase {
        "failed" => unattended_active,
        "waiting" => unattended_active && (awaiting.is_some() || has_assistant_text),
        _ => unattended_active && has_assistant_text,
    };
    let d_newly_completed = if durable && phase == "succeeded" {
        let lineage_kind = state
            .stored
            .messages
            .iter()
            .rev()
            .find(|row| is_role(row, "user") && store::text(row, "turnId") == turn_id)
            .and_then(|row| optional_text(row, "taskSource"))
            .filter(|source| source == "trigger");
        crate::app::standalone_events::completed(app, &record, turn_id, lineage_kind.as_deref())
            .await
    } else {
        false
    };
    if d_newly_completed && !is_system_session {
        let app_for_review = Arc::clone(app);
        let sid_for_review = id.to_owned();
        tokio::spawn(async move {
            let _ = crate::app::memory_auto::maybe_enqueue_memory_review(
                &app_for_review,
                &sid_for_review,
            )
            .await;
        });
    }
    // Kick off asynchronous Aux goal/phase/goalState classification on settled
    // chat turns (`D`, or `W` when no goal has been extracted yet).
    let will_spawn_classify = durable
        && !is_system_session
        && store::text(&state.stored.record, "kind") == "chat"
        && matches!(
            final_classify_state,
            Some("D") | Some("W") if final_classify_state == Some("D") || prior_goal_empty
        );
    let label = record["label"].as_str().unwrap_or("");
    let should_push_d = durable && effective_classify == "D" && d_newly_completed && !held;
    let defer_d_push = should_push_d
        && will_spawn_classify
        && app.aux_jobs.get().is_some()
        && crate::app::aux_transport::status_summary(&app.data_root)["configured"] == true;
    if will_spawn_classify {
        let msgs: Vec<Value> = state
            .stored
            .messages
            .iter()
            .rev()
            .take(8)
            .map(js::to_serde)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let anchor_message_id = multicc_core::turn_classify::latest_anchor_message_id(&msgs);
        crate::app::turn_classify::spawn_turn_classify(
            app.clone(),
            crate::app::turn_classify::TurnClassifyTrigger {
                session_id: id.to_owned(),
                turn_id: Some(turn_id.to_owned()),
                task_id: turn.task.clone(),
                anchor_message_id,
                latest_reply: (!content.trim().is_empty()).then(|| content.clone()),
                source: "turn-end",
                push_deferral: defer_d_push.then(|| crate::app::turn_classify::TurnPushDeferral {
                    label: label.to_owned(),
                    fallback_goal: goal.clone(),
                }),
            },
        );
    }
    if durable && !is_system_session {
        crate::app::message_search_worker::notify_session_updated(app, id);
    }
    if should_push_d && !defer_d_push {
        crate::app::web_push::turn_notification_with(
            app,
            &crate::app::web_push::TurnNotificationSpec {
                session_id: id,
                label,
                classify_state: "D",
                goal_state: None,
                body: (!goal.trim().is_empty()).then_some(goal.as_str()),
                turn_id: Some(turn_id),
                error_category: None,
                bypass_cooldown: false,
            },
        );
    } else if durable
        && effective_classify == "W"
        && (!is_system_session || turn.task.is_some())
        && !held
        && (phase != "succeeded" || d_newly_completed)
    {
        crate::app::web_push::turn_notification_with(
            app,
            &crate::app::web_push::TurnNotificationSpec {
                session_id: id,
                label,
                classify_state: "W",
                goal_state: None,
                body: (!goal.trim().is_empty()).then_some(goal.as_str()),
                turn_id: Some(turn_id),
                error_category: None,
                bypass_cooldown: false,
            },
        );
    } else if durable && phase == "failed" && (!is_system_session || turn.task.is_some()) && !held {
        let err_cat = optional_text(&api_error, "category");
        crate::app::web_push::turn_notification_with(
            app,
            &crate::app::web_push::TurnNotificationSpec {
                session_id: id,
                label,
                classify_state: "E",
                goal_state: None,
                body: error_notice.as_deref(),
                turn_id: Some(turn_id),
                error_category: err_cat.as_deref(),
                bypass_cooldown: false,
            },
        );
    }
    host.hub.clear_replay(id);
    host.publish(
        id,
        turn.attribute(value(json!({"type":"stream_end","turnId":turn_id}))),
        false,
    );
    let unattended = durable.then(|| {
        let mut facts = match phase {
            "succeeded" | "waiting" => {
                json!({"kind":"settle","settle":if awaiting.is_some() { "W" } else { "D" }})
            }
            "released" => json!({"kind":"cancel","cancelSource":turn.cancel_source}),
            _ => json!({"kind":"fault","faultCategory":optional_text(&api_error, "category"),
                "retryScheduled":false,"handoffPending":false,
                "retryNotBefore":js::to_serde(&property(&api_error, "retryAt"))}),
        };
        facts["turnId"] = json!(turn_id);
        facts["taskId"] = json!(turn.task);
        facts["anchorMessageId"] = json!(state
            .stored
            .messages
            .iter()
            .rev()
            .find(|row| store::text(row, "turnId") == turn_id)
            .and_then(|row| optional_text(row, "id")));
        facts
    });
    (phase, awaiting, content, unattended)
}

async fn publish_codex_usage(
    app: &App,
    id: &str,
    state: &mut Session,
    turn: &Active,
    event_usage: &Value,
) {
    let provider = store::text(&turn.route.scope, "providerId");
    let host = &app.native_chat;
    let _serial = host.usage_lock.lock().await;
    let root = app.data_root.clone();
    let session = id.to_owned();
    let usage = event_usage.clone();
    let saved = shell::blocking(move || {
        let totals = usage::record(&root, &session, &provider, &usage)?;
        let windows = usage::windows(&root, &session, &provider);
        Ok((totals, windows))
    })
    .await;
    match saved {
        Ok((totals, windows)) => {
            if let Some(totals) = totals {
                state.stored.token_usage = value(totals);
            }
            match windows {
                Ok(windows) => host.publish(
                    id,
                    turn.attempt_frame(value(
                        json!({"type":"provider_token_stats","windows":windows}),
                    )),
                    false,
                ),
                Err(error) => {
                    eprintln!("[multicc-gateway] native Codex usage windows failed: {error}")
                }
            }
        }
        Err(error) => eprintln!("[multicc-gateway] native Codex usage write failed: {error}"),
    }
}

async fn publish_role_usage(
    app: &App,
    id: &str,
    turn: &Active,
    usage: &Value,
    has_agent_tool: bool,
) {
    let provider = store::text(&turn.route.scope, "providerId");
    let name = js::js_to_string(&turn.route.provider_name).to_string_lossy();
    let model = if turn.route.model.is_nullish() {
        json!("_default_")
    } else {
        js::to_serde(&turn.route.model)
    };
    let Some(role) = turn
        .observed_roles
        .snapshot(&provider, &name, &model, usage, has_agent_tool)
    else {
        return;
    };
    let host = &app.native_chat;
    let root = app.data_root.clone();
    let snapshot = role.clone();
    let written = shell::blocking(move || {
        let day = chrono::Local::now().date_naive().to_string();
        multicc_core::usage::record_role_turn(&root, &day, &snapshot)
    })
    .await;
    if let Err(error) = written {
        eprintln!("[multicc-gateway] native role usage write failed: {error}");
        return;
    }
    host.role_snapshots
        .lock()
        .await
        .insert(id.to_owned(), role.clone());
    host.publish(
        id,
        turn.attribute(value(json!({"type":"role_token_stats","role":role}))),
        false,
    );
}

enum AssistantEnd<'a> {
    Completed(&'a V, &'a V),
    WaitingForUser,
    Cancelled,
    Failed,
}

async fn save_assistant(
    host: &Host,
    id: &str,
    state: &mut Session,
    turn: &mut Active,
    content: String,
    end: AssistantEnd<'_>,
    (cumulative, epoch): (&V, &V),
) -> Result<(), String> {
    if content.is_empty()
        && turn.tools.is_empty()
        && (!matches!(end, AssistantEnd::Completed(..)) || turn.delivery.is_none())
    {
        return Ok(());
    }
    let mut row = value(json!({"role":"assistant","content":content}));
    if !turn.tools.is_empty() {
        quota_guard::set(
            &mut row,
            "tools",
            value(json!(std::mem::take(&mut turn.tools))),
        );
    }
    if let AssistantEnd::Completed(cost, usage) = end {
        if let Some(checkpoint) =
            history::pending_checkpoint(&state.stored.record).and_then(|handoff| handoff.get("id"))
        {
            quota_guard::set(&mut row, "contextCheckpointId", checkpoint.clone());
        }
        quota_guard::set(
            &mut row,
            "cost",
            if cost.is_nullish() {
                V::Null
            } else {
                cost.clone()
            },
        );
        quota_guard::set(&mut row, "usage", usage.clone());
        if !cumulative.is_nullish() {
            quota_guard::set(&mut row, "usageCumulative", cumulative.clone());
            quota_guard::set(&mut row, "usageEpoch", epoch.clone());
        }
        quota_guard::set(&mut row, "modelAttribution", turn.route.model_attribution());
        if turn.timeline.is_some() {
            quota_guard::set(
                &mut row,
                "durationMs",
                V::Number(turn.start.elapsed().as_millis() as f64),
            );
            if let Some(timeline) = turn.timeline_frame() {
                quota_guard::set(&mut row, "timeline", timeline);
            }
        }
    } else {
        quota_guard::set(&mut row, "partial", V::Bool(true));
        if matches!(end, AssistantEnd::Cancelled) {
            quota_guard::set(&mut row, "cancelled", V::Bool(true));
        }
        if matches!(end, AssistantEnd::Failed) {
            quota_guard::set(&mut row, "error", V::Bool(true));
            quota_guard::set(&mut row, "modelAttribution", turn.route.model_attribution());
            if turn.timeline.is_some() {
                quota_guard::set(
                    &mut row,
                    "durationMs",
                    V::Number(turn.start.elapsed().as_millis() as f64),
                );
                if let Some(timeline) = turn.timeline_frame() {
                    quota_guard::set(&mut row, "timeline", timeline);
                }
            }
        }
    }
    quota_guard::set(&mut row, "ts", V::Number(auth_runtime::now_ms()));
    quota_guard::set(&mut row, "turnId", V::from(turn.id.as_str()));
    for (field, value) in [("taskId", &turn.task), ("deliveryId", &turn.delivery)] {
        if let Some(value) = value {
            quota_guard::set(&mut row, field, V::from(value.as_str()));
        }
    }
    quota_guard::set(
        &mut row,
        "id",
        V::from(new_id("m").map_err(|(_, error)| error)?),
    );
    save_row(&mut state.stored, row.clone()).await?;
    host.publish(id, metadata(&row), false);
    Ok(())
}

/// Only warn a connecting client about an unverified writer fence when neither
/// an active turn nor the task-shell pump owns the session. Task-shell turns
/// clear `state.active` in `finish()` before `writer.stop()`/`park()` (which
/// scans worktree revisions) and `completeNativeWriter` finish clearing
/// `nativeWriter`, so `state.shell_worker == true` is a normal teardown window.
fn should_report_unverified_writer_on_attach(
    has_active: bool,
    shell_worker: bool,
    category: &V,
) -> bool {
    !has_active && !shell_worker && turn_runtime::pending_writer(category).is_some()
}

#[cfg(test)]
mod attach_writer_fence_tests {
    use super::*;

    #[test]
    fn suppresses_writer_fence_warning_while_shell_worker_is_tearing_down() {
        let with_writer = value(json!({
            "nativeWriter": {
                "turnId": "turn_test_1",
                "transport": "stopped"
            }
        }));
        assert!(
            !should_report_unverified_writer_on_attach(false, true, &with_writer),
            "task-shell teardown owns nativeWriter until completeNativeWriter finishes"
        );
        assert!(
            !should_report_unverified_writer_on_attach(true, false, &with_writer),
            "active turn owns its writer"
        );
        assert!(
            should_report_unverified_writer_on_attach(false, false, &with_writer),
            "idle session with lingering nativeWriter still surfaces writer_stop_unverified"
        );
        let cleared = value(json!({ "nativeWriter": null }));
        assert!(!should_report_unverified_writer_on_attach(
            false, false, &cleared
        ));
    }
}

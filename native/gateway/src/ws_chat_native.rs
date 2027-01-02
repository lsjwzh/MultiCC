//! Rust-only host for the production chat WebSocket. A session's lock orders
//! durable transcript writes, replay snapshots and live fan-out. Provider IO
//! runs outside this lock, and connection loss does not abandon a turn.
mod air;
mod auth;
mod claude_resident;
mod cli_handoff;
pub(crate) use cli_handoff::switch_cli;
pub(crate) mod first_tasks;
pub(crate) mod frames;
pub(crate) mod history;
mod im;
mod launch;
#[path = "app/session_routes/native_state.rs"]
pub(crate) mod lifecycle;
mod mention;
pub(crate) mod network_guard;
pub(crate) mod orchestration;
pub(crate) mod provider;
mod question;
pub(crate) mod question_delivery;
mod route;
pub(crate) mod session_list;
mod shell;
mod shell_http;
mod store;
mod turn_execute;
mod turn_finalization;
mod turn_prepare;
mod turn_runtime;

pub(crate) use multicc_cli_runner::{cli_runner, codex, prompt_assembly, usage};
use store::HISTORY_PAGE;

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
use turn_execute::{remember_codex_thread, run_turn};
use turn_finalization::{finish, observe, report_unattended, TurnEnd};
use turn_prepare::{
    apply_auto_cross_cli_switch_record, codex_input_ack, codex_requires_provider_host,
    move_session_to_agy_account, prepare_turn, RunningTurn, TurnInput, TurnRunner,
};

const SEND_TIMEOUT: Duration = Duration::from_secs(5);
const CLOSE_GRACE: Duration = Duration::from_secs(30);
const QUEUE_CAPACITY: usize = 512;
const QUEUE_BYTES: usize = 8 * 1024 * 1024;
const MAX_OUTPUT_BYTES: usize = 4 * 1024 * 1024;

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
    pub(crate) last_queue_snapshot: Option<String>,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CancelSignal {
    /// First cancellation request for this active turn; signal delivered.
    Signalled,
    /// This exact active turn is already being cancelled (idempotent join).
    AlreadyCancelling,
    /// Turn runner channel already closed without a recorded cancellation.
    AlreadyEnded,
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

    fn request_cancel(&mut self) -> CancelSignal {
        self.request_cancel_for("manual_cancel")
    }

    fn request_cancel_for(&mut self, source: &'static str) -> CancelSignal {
        drop(self.router_lease.take());
        if let Some(cancel) = self.cancel.take() {
            self.cancel_source = Some(source);
            if cancel.send(()).is_ok() {
                CancelSignal::Signalled
            } else {
                CancelSignal::AlreadyEnded
            }
        } else if self.cancel_source.is_some() {
            CancelSignal::AlreadyCancelling
        } else {
            CancelSignal::AlreadyEnded
        }
    }
}

/// Candidate raw message ids for a client-supplied message id.
///
/// Task-shell views address bubbles with a composite `<sourceSessionId>:<messageId>`
/// id (see `ChatShellView.record` / `chat-shell-entry.js`), while persisted
/// transcript rows only carry the raw `<messageId>`. Try the exact value first,
/// then the part after the first colon.
pub(crate) fn message_id_candidates(raw: &str) -> Vec<&str> {
    let trimmed = raw.trim();
    let mut out = vec![trimmed];
    if let Some((_, tail)) = trimmed.split_once(':') {
        let tail = tail.trim();
        if !tail.is_empty() && tail != trimmed {
            out.push(tail);
        }
    }
    out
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

        let live_context = |active: &Active| -> Value {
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
            ctx
        };

        let target_id = message_id.map(str::trim).filter(|s| !s.is_empty());
        if target_id.is_none() {
            if let Some(active) = state.active.as_ref() {
                return Some(live_context(active));
            }
        }

        let found_idx = if let Some(mid) = target_id {
            message_id_candidates(mid)
                .into_iter()
                .find_map(|candidate| {
                    state.stored.messages.iter().rposition(|row| {
                        store::optional_text(row, "id").as_deref() == Some(candidate)
                    })
                })
        } else {
            state
                .stored
                .messages
                .iter()
                .rposition(|row| is_role(row, "assistant"))
        };
        let Some(idx) = found_idx else {
            // The bubble isn't a persisted row: usually it's the live tail,
            // which has no server id yet (or a composite shell id whose raw
            // half hasn't been written). Explain the running turn instead of
            // claiming there is nothing to explain.
            return state.active.as_ref().map(|active| live_context(active));
        };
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

    /// Non-blocking check for whether this gateway process currently owns an
    /// active turn, task-shell worker, resident CLI lane, or lifecycle section
    /// for `id`. A contented session mutex is conservatively treated as owned
    /// so background recovery never races a live turn transition.
    pub(crate) async fn is_in_memory_owned(&self, id: &str) -> bool {
        let Some(session) = self.loaded(id).await else {
            return false;
        };
        let owned = match session.try_lock() {
            Ok(state) => {
                state.active.is_some()
                    || state.shell_worker
                    || state.resident_claude.is_some()
                    || state.lifecycle_busy.load(Ordering::Acquire)
            }
            Err(_) => true,
        };
        owned
    }

    /// Collects every session id currently owned in memory by this gateway
    /// process (including sessions whose mutex is currently held).
    pub(crate) async fn owned_session_ids(&self) -> std::collections::HashSet<String> {
        let cells: Vec<(String, Arc<Mutex<Session>>)> = self
            .sessions
            .lock()
            .await
            .iter()
            .filter_map(|(id, cell)| cell.get().cloned().map(|s| (id.clone(), s)))
            .collect();
        let mut owned = std::collections::HashSet::new();
        for (id, session) in cells {
            let is_owned = match session.try_lock() {
                Ok(state) => {
                    state.active.is_some()
                        || state.shell_worker
                        || state.resident_claude.is_some()
                        || state.lifecycle_busy.load(Ordering::Acquire)
                }
                Err(_) => true,
            };
            if is_owned {
                owned.insert(id);
            }
        }
        owned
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
        self.lifecycle_mutex(id).lock_owned().await
    }

    /// Non-blocking lifecycle acquisition for best-effort background tasks
    /// (such as opportunistic fast-forward worktree sync) that must never
    /// queue behind turn admission or manual Git transactions.
    pub(crate) fn try_lock_lifecycle(&self, id: &str) -> Option<OwnedMutexGuard<()>> {
        self.lifecycle_mutex(id).try_lock_owned().ok()
    }

    fn lifecycle_mutex(&self, id: &str) -> Arc<Mutex<()>> {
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

    /// Non-blocking runtime probe: returns `None` when the session mutex is
    /// currently held by another task, letting callers conservatively treat
    /// the session as busy without risking lock-order inversion.
    pub(crate) async fn try_runtime(&self, id: &str) -> Option<SessionRuntime> {
        let mut runtime = SessionRuntime::default();
        if let Some(state) = self.loaded(id).await {
            let state = state.try_lock().ok()?;
            runtime.active_turn_id = state.active.as_ref().map(|turn| turn.id.clone());
            runtime.shell_worker = state.shell_worker;
            runtime.last_activity = state.last_activity;
            runtime.resident_alive = state
                .resident_claude
                .as_ref()
                .is_some_and(|resident| resident.lane.alive());
        }
        runtime.clients = self.hub.client_count(id);
        Some(runtime)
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
        if !replay && self.hub.client_count(id) == 0 {
            return;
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
                match app.session_records() {
                    Ok(owner) => {
                        shell::blocking(move || {
                            let records = owner.read(|tables| {
                                tables
                                    .sessions
                                    .values()
                                    .map(|row| {
                                        let mut slim = Vec::with_capacity(3);
                                        for key in ["id", "taskExecutionSlot", "dirId"] {
                                            if let Some(val) = row.get(key) {
                                                slim.push((js::JsString::from(key), val.clone()));
                                            }
                                        }
                                        V::Object(slim)
                                    })
                                    .collect::<Vec<_>>()
                            })?;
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
            let orchestration_file = root.join("orchestration.sqlite");
            let (saved_question, queue, schedule_truth) =
                multicc_core::orchestration_store::chat_connect_snapshot(
                    &orchestration_file,
                    &session_id,
                )?;
            let question = question::from_saved(&record, saved_question)?;
            Ok((question, Ok::<_, String>(queue), schedule_truth))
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
    // Initial frames already own the data needed for this connection. Do
    // not pin a second replay window for the lifetime of the socket.
    drop(std::mem::take(&mut attached.replay));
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
                match frame.frame {
                    Frame::Text(data) => {
                        let Ok(text) = tokio_tungstenite::tungstenite::Utf8Bytes::try_from(data) else { break };
                        if !send_message(&mut socket, Message::Text(text)).await {
                            if *attached.connection.overflow.borrow() {
                                close_socket(&mut socket, Some(1013), "slow_client").await;
                            }
                            break;
                        }
                    }
                    Frame::Close { code, reason } => {
                        close_socket(&mut socket, Some(code), &reason).await;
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
    if !permission.is_empty()
        && prompt
            .as_deref()
            .is_some_and(multicc_relay_transport::host_exec::is_allow_once_answer)
        && message.get("userInputRequestId").is_some()
    {
        host.send(
            connection,
            error_frame("forbidden", "共享会话不能批准主机越界执行"),
        );
        return;
    }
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
            let outcome = match replay {
                Ok(Ok(Some(frame))) => shell::SubmitOutcome::frame(frame),
                Ok(Err(error)) => shell::SubmitOutcome::frame(error.frame(client_id)),
                Err(error) => shell::SubmitOutcome::frame(
                    Rejection::state("task_shell_failed", error.to_string()).frame(client_id),
                ),
                Ok(Ok(None)) => {
                    submit_from_shell(app, id, session, shell_route, &input_message, shared).await
                }
            };
            let frame = outcome.frame;
            let queue_frame = outcome.queue_frame;
            let queued =
                if kind != "cancel" && frame.get("type") == Some(&V::from("task_shell_routed")) {
                    optional_text(&frame, "sessionId").zip(optional_text(&frame, "taskId"))
                } else {
                    None
                };
            host.send(connection, frame);
            for sync in outcome.sync_frames {
                host.send(connection, sync);
            }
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
) -> shell::SubmitOutcome {
    let Some(shell_id) = route.id.filter(|_| !shared) else {
        return shell::submit(app, addressed, session, route, message, None).await;
    };
    let intent = multicc_core::task_shell::chat::intent(message);
    let (task, target) = match shell::linked_target(app, shell_id, addressed, intent).await {
        Ok(found) => found,
        Err(error) => return shell::SubmitOutcome::frame(shell::delivery_error(&error)),
    };
    let target_session = if target == addressed {
        Arc::clone(session)
    } else {
        let _lifecycle = app.native_chat.lock_lifecycle(&target).await;
        match app.native_chat.session(app, &target).await {
            Ok(session) => session,
            Err(error) => return shell::SubmitOutcome::frame(shell::delivery_error(&error)),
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

/// Periodically reaps pending writers whose holder process is provably dead
/// (see `turn_runtime::recover_dead`), so a stale write fence heals without a
/// gateway restart. Recovered turns are settled through the same queue path
/// as startup recovery.
pub(crate) async fn run_dead_writer_reaper(app: Arc<App>) {
    let mut tick = tokio::time::interval(Duration::from_secs(60));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let recovered = match turn_runtime::recover_dead(&app).await {
            Ok(recovered) => recovered,
            Err(error) => {
                eprintln!("[multicc-gateway] dead writer reaper scan failed: {error}");
                continue;
            }
        };
        if recovered.is_empty() {
            continue;
        }
        let ids = recovered
            .iter()
            .map(|(id, _)| id.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        eprintln!("[multicc-gateway] dead writer reaper recovered session(s): {ids}");
        if let Err(error) = recover_shell_queue(&app, recovered).await {
            eprintln!("[multicc-gateway] dead writer reaper settle failed: {error}");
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
    let live_owned = app.native_chat.owned_session_ids().await;
    let live_owned_for_blocking = live_owned.clone();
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
        let mut commit_cmd = json!({
            "expectedRevision":prepared["state"]["revision"],"expectedDataVersion":prepared["dataVersion"],
            "at":at,"updatedAt":at,"facts":prepared["facts"]});
        if !live_owned_for_blocking.is_empty() {
            let mut skip: Vec<&str> = live_owned_for_blocking.iter().map(String::as_str).collect();
            skip.sort_unstable();
            commit_cmd["skipSessionIds"] = json!(skip);
        }
        queue.request("scheduleRecoverOwnedCommitExperimental", &commit_cmd)?;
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
            if live_owned_for_blocking.contains(&id) {
                continue;
            }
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
            eprintln!(
                "[multicc-gateway] queued workspace recovery failed ({id}): {} ({})",
                error.code, error.message
            );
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
    let (phase, awaiting, text, unattended, failure) =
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
        failure,
    };
    if let Some((writer, delivery)) = recovery.shell {
        let mut completed = false;
        match writer.stop(true, Some(&end)).await {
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
    air_workspace::restore(app, id).await.map_err(|error| {
        (
            crate::app::directory_list::WorkspaceError::static_code(&error.code),
            error.message,
        )
    })?;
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
    } else if is_role(row, "assistant") {
        if let Some(progress) = row.get("turnProgress").filter(|v| !v.is_nullish()) {
            props.push(("turnProgress", progress.clone()));
        }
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

/// Only warn a connecting client about an unverified writer fence when neither
/// an active turn nor the task-shell pump owns the session. Task-shell turns
/// clear `state.active` in `finish()` before `writer.stop()`/`park()` (which
/// scans worktree revisions) and atomic delivery completion finish clearing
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
            "task-shell teardown owns nativeWriter until delivery completion"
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

//! Durable execution fences for the shared native chat host.
use super::{
    codex, error_frame, observe, question, question_delivery, remember_codex_thread, shell, store,
    value, Session,
};
use crate::{
    app::App,
    cli_relay_client::{
        run_bound_relay_turn, LocalRouterConfig, RelayCli, RelayCompletion, RelayTurn,
        RelayTurnError, RelayWriterTurn,
    },
};
use multicc_core::{
    chat_turn_host::{self, Outcome, RunResult},
    exact_secret::{normalize_secrets, Secrets},
    js::{self, JsString, JsValue as V},
    writer_group::{self, ChatWriter},
};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    ops::ControlFlow,
    path::Path,
    time::{Duration, Instant},
};
use tokio::sync::{oneshot, Mutex};

const STOP_PROOF_GRACE: Duration = Duration::from_secs(3);
const STOP_PROOF_POLL: Duration = Duration::from_millis(100);

/// A pending writer whose workspace lease stopped moving for longer than this
/// is eligible for the periodic dead-writer reaper. Fresh records are left to
/// the normal turn flow (including its stop handshake), so the reaper never
/// races an in-flight or just-finished turn.
const DEAD_WRITER_MIN_AGE_MS: i64 = 10 * 60 * 1000;

/// Upper bound for one writer transition against the orchestration owner.
///
/// A transition is a short SQLite write performed by a local child process;
/// 20s tolerates slow disks and schema upgrades while staying below the 30s
/// owner transport timeout (so the caller gets this specific error first) and
/// far below the 10-minute native turn idle deadline. Without this bound a
/// wedged owner recorded by `started(pid)` prevented `initialize`/the prompt
/// from ever reaching a freshly spawned CLI.
const OWNER_TRANSITION_TIMEOUT: Duration = Duration::from_secs(20);

pub(super) fn reservation(turn: &str, attempt: &str, workspace: Option<&Value>) -> Value {
    json!({
        "turnId":turn, "attemptId":attempt, "transport":"reserved",
        "workspaceWriter":workspace
    })
}

pub(super) fn pending_writer(category: &V) -> Option<&V> {
    category
        .get("nativeWriter")
        .filter(|writer| matches!(writer, V::Object(_)))
}

pub(super) fn resident_writer(category: &V) -> Option<&V> {
    category
        .get("residentWriter")
        .filter(|writer| matches!(writer, V::Object(_)))
}

pub(super) async fn assert_idle(app: &App, id: &str, record: &V) -> Result<(), String> {
    let (root, id, record) = (app.data_root.clone(), id.to_owned(), record.clone());
    shell::blocking(move || {
        let snapshot = question::read(&root, &id, &record)?;
        if pending_writer(&snapshot.category).is_some() {
            return Err("writer_stop_unverified".into());
        }
        Ok(())
    })
    .await
}

pub(super) async fn transition(
    app: &App,
    id: &str,
    record: &V,
    command: Value,
) -> Result<(), String> {
    let action = command
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_owned();
    let (scheduler, session, record) = (app.orchestration.clone(), id.to_owned(), record.clone());
    let started = Instant::now();
    let bounded = tokio::time::timeout(
        OWNER_TRANSITION_TIMEOUT,
        shell::blocking(move || {
            let outcome = question::transition(&scheduler, &session, &record, value(command))?;
            if outcome.result["ok"] == true {
                Ok(())
            } else {
                Err(outcome.result["code"]
                    .as_str()
                    .unwrap_or("writer_transition_rejected")
                    .to_owned())
            }
        }),
    )
    .await;
    match bounded {
        Ok(result) => result,
        Err(_) => {
            let elapsed_ms = started.elapsed().as_millis();
            eprintln!(
                "[multicc-gateway] writer transition timed out (session {id}, step {action}, after {elapsed_ms}ms)"
            );
            // The turn's existing failure path surfaces this to the user; a
            // later failover attempt must be able to recover without a stale
            // error bubble from the failed attempt.
            Err(format!(
                "chat_writer_transition_timeout: native writer startup timed out after {elapsed_ms}ms waiting for the session work owner ({action})"
            ))
        }
    }
}

pub(super) async fn local_guard(app: &App, turn: &str) -> Result<ChatWriter, String> {
    let path = ChatWriter::path(&app.data_root, turn).map_err(|error| error.to_string())?;
    shell::blocking(move || ChatWriter::acquire(&path).map_err(|error| error.to_string())).await
}

pub(super) async fn local_start(
    app: &App,
    id: &str,
    record: &V,
    turn: &str,
    pid: i32,
) -> Result<(), String> {
    let group = u32::try_from(pid).map_err(|_| "invalid native writer pid")?;
    let birth = shell::blocking(move || Ok(writer_group::birth(group))).await?;
    transition(
        app, id, record,
        json!({"action":"startNativeWriter","turnId":turn,"transport":"local","pid":pid,"birth":birth}),
    )
    .await
}

pub(super) async fn local_restart(
    app: &App,
    id: &str,
    record: &V,
    turn: &str,
    attempt: &str,
    pid: i32,
) -> Result<(), String> {
    let group = u32::try_from(pid).map_err(|_| "invalid native writer pid")?;
    let birth = shell::blocking(move || Ok(writer_group::birth(group))).await?;
    transition(
        app,
        id,
        record,
        json!({
            "action": "startNativeWriter",
            "turnId": turn,
            "attemptId": attempt,
            "transport": "local",
            "pid": pid,
            "birth": birth,
            "retry": true,
        }),
    )
    .await
}

pub(super) async fn remote_restart(
    app: &App,
    id: &str,
    record: &V,
    turn: &str,
    attempt: &str,
) -> Result<(), String> {
    transition(
        app,
        id,
        record,
        json!({
            "action": "startNativeWriter",
            "turnId": turn,
            "attemptId": attempt,
            "transport": "remote",
            "retry": true,
        }),
    )
    .await
}

pub(super) async fn stop_proof(
    app: &App,
    id: &str,
    record: &V,
    turn: &str,
    stopped: bool,
) -> Result<(), String> {
    stop_proof_with_grace(app, id, record, turn, stopped, STOP_PROOF_GRACE).await
}

async fn wait_for_writer_release(path: &Path, grace: Duration) -> Result<bool, String> {
    let deadline = Instant::now() + grace;
    loop {
        let probe = path.to_path_buf();
        let held =
            shell::blocking(move || ChatWriter::held(&probe).map_err(|error| error.to_string()))
                .await?;
        if !held {
            return Ok(true);
        }
        if grace.is_zero() || Instant::now() >= deadline {
            return Ok(false);
        }
        tokio::time::sleep(STOP_PROOF_POLL).await;
    }
}

async fn stop_proof_with_grace(
    app: &App,
    id: &str,
    record: &V,
    turn: &str,
    stopped: bool,
    grace: Duration,
) -> Result<(), String> {
    if !stopped {
        return Err("writer_stop_unverified".into());
    }
    let path = ChatWriter::path(&app.data_root, turn).map_err(|error| error.to_string())?;
    if !wait_for_writer_release(&path, grace).await? {
        return Err("writer_stop_unverified".into());
    }
    transition(
        app,
        id,
        record,
        json!({"action":"confirmNativeWriterExit","turnId":turn}),
    )
    .await
}

async fn ensure_writer_process_stopped(writer: &V) -> Result<(), String> {
    let transport = store::text(writer, "transport");
    match transport.as_str() {
        "reserved" | "stopped" => Ok(()),
        "local" | "parked" => {
            #[cfg(not(unix))]
            return Err("local writer exit could not be verified after restart".into());
            #[cfg(unix)]
            {
                let pid = writer
                    .get("pid")
                    .and_then(|pid| match pid {
                        V::Number(pid)
                            if *pid >= 2.0 && pid.fract() == 0.0 && *pid <= i32::MAX as f64 =>
                        {
                            Some(*pid as u32)
                        }
                        _ => None,
                    })
                    .ok_or("missing local writer pid")?;
                if writer_group::alive(pid) {
                    let expected = store::optional_text(writer, "birth")
                        .ok_or("missing writer birth identity")?;
                    let observed = shell::blocking(move || Ok(writer_group::birth(pid))).await?;
                    if observed.as_deref() != Some(expected.as_str())
                        || !writer_group::stop_owned(pid).await
                    {
                        return Err("orphan process group exit could not be verified".into());
                    }
                }
                Ok(())
            }
        }
        "remote" => Err("remote writer exit was not confirmed".into()),
        _ => Err("invalid native writer state".into()),
    }
}

/// Re-verifies an in-memory `unverified_stop` turn against the same PID,
/// process-birth, and flock invariants used during startup recovery.
/// Returns `Ok(())` only once the writer is proven stopped and
/// `confirmNativeWriterExit` has succeeded (or `nativeWriter` is already clear
/// and the guard flock is not held).
pub(super) async fn verify_unverified_writer_stopped(
    app: &App,
    id: &str,
    record: &V,
    turn: &str,
) -> Result<(), String> {
    let (root, session, rec) = (app.data_root.clone(), id.to_owned(), record.clone());
    let writer = shell::blocking(move || {
        let snapshot = question::read(&root, &session, &rec)?;
        Ok(pending_writer(&snapshot.category).cloned())
    })
    .await?;
    if let Some(writer) = writer {
        if store::optional_text(&writer, "turnId").as_deref() != Some(turn) {
            return Err("writer_lease_stale".into());
        }
        ensure_writer_process_stopped(&writer).await?;
        stop_proof_with_grace(app, id, record, turn, true, Duration::ZERO).await
    } else {
        let path = ChatWriter::path(&app.data_root, turn).map_err(|error| error.to_string())?;
        let held =
            shell::blocking(move || ChatWriter::held(&path).map_err(|error| error.to_string()))
                .await?;
        if held {
            return Err("writer_stop_unverified".into());
        }
        Ok(())
    }
}

pub(super) async fn remove_guard(app: &App, turn: &str) {
    if let Ok(path) = ChatWriter::path(&app.data_root, turn) {
        let _ = tokio::fs::remove_file(path).await;
    }
}

#[derive(Default)]
struct PriorTurn {
    succeeded: bool,
    anchor: Option<String>,
    task: Option<String>,
    delivery: Option<String>,
}

fn prior_result(root: &Path, id: &str, turn: &str) -> Result<PriorTurn, String> {
    if multicc_core::chat_history_file::safe_stem(id.encode_utf16()) != id {
        return Err("invalid recovery session id".into());
    }
    let path = multicc_core::chat_history_file::transcript_path(&root.join("chat_history"), id);
    let mut prior = PriorTurn::default();
    let turn = V::from(turn);
    multicc_core::chat_history_file::visit_transcript(&path, |row| {
        let assistant = super::is_role(&row, "assistant");
        if row.get("turnId") != Some(&turn) || (!assistant && !super::is_role(&row, "user")) {
            return;
        }
        prior.succeeded |= assistant && row.get("partial") != Some(&V::Bool(true));
        if let Some(anchor) = store::optional_text(&row, "id") {
            prior.anchor = Some(anchor);
        }
        if let Some(task) = store::optional_text(&row, "taskId") {
            prior.task = Some(task);
        }
        if let Some(delivery) = store::optional_text(&row, "deliveryId") {
            prior.delivery = Some(delivery);
        }
    })
    .map_err(|error| error.to_string())?;
    Ok(prior)
}

async fn recover_writer(
    app: &App,
    id: &str,
    record: &V,
    writer: &V,
) -> Result<Option<Value>, String> {
    let turn = store::optional_text(writer, "turnId").ok_or("invalid recovery turn")?;
    let path = ChatWriter::path(&app.data_root, &turn).map_err(|error| error.to_string())?;
    ensure_writer_process_stopped(writer).await?;
    stop_proof(app, id, record, &turn, true).await?;
    let (root, execution, turn_id, workspace) = (
        app.data_root.clone(),
        id.to_owned(),
        turn.clone(),
        writer
            .get("workspaceWriter")
            .cloned()
            .filter(|workspace| matches!(workspace, V::Object(_))),
    );
    let prior = shell::blocking(move || {
        let prior = prior_result(&root, &execution, &turn_id)?;
        if let Some(workspace) = workspace {
            use multicc_core::js::to_serde;
            let facts = to_serde(&workspace);
            if facts["sessionId"] != execution.as_str() {
                return Err("workspace writer scope mismatch".into());
            }
            shell::task_store(&root)?.recover_stopped_chat_writer(&facts, shell::now())?;
        }
        Ok(prior)
    })
    .await?;
    transition(
        app,
        id,
        record,
        json!({"action":"finishNative","turnId":turn,"succeeded":prior.succeeded}),
    )
    .await?;
    let _ = tokio::fs::remove_file(path).await;

    let Some(anchor) = prior.anchor else {
        return Ok(None);
    };
    let (root, id, record) = (app.data_root.clone(), id.to_owned(), record.clone());
    let pending = shell::blocking(move || Ok(question::read(&root, &id, &record)?.pending)).await?;
    let awaiting = pending.get("turnId") == Some(&V::from(turn.as_str()))
        && store::optional_text(&pending, "requestId").is_some()
        && multicc_core::session_question::is_open(&pending);
    let mut facts = if awaiting || prior.succeeded {
        json!({"kind":"settle","settle":if awaiting { "W" } else { "D" }})
    } else {
        json!({"kind":"cancel","cancelSource":"restart_recovery"})
    };
    facts["turnId"] = json!(turn);
    facts["taskId"] = json!(prior.task);
    facts["anchorMessageId"] = json!(anchor);
    facts["deliveryId"] = json!(prior.delivery);
    Ok(Some(facts))
}

/// Reap a process whose session-level guard survived the gateway. This is
/// done before recovering a pending turn, including a reserved turn that may
/// not yet have recorded the resident PID.
async fn stop_orphan_resident(app: &App, resident: &V) -> Result<(), String> {
    // pid/expected/path feed the unix kill path below; windows bails out first.
    #[cfg_attr(windows, allow(unused_variables))]
    let pid = match resident.get("pid") {
        Some(V::Number(n)) if *n >= 2.0 && n.fract() == 0.0 && *n <= i32::MAX as f64 => *n as u32,
        _ => return Err("missing resident writer pid".into()),
    };
    #[cfg_attr(windows, allow(unused_variables))]
    let expected =
        store::optional_text(resident, "birth").ok_or("missing resident writer birth")?;
    let guard =
        store::optional_text(resident, "guardTurnId").ok_or("missing resident writer guard")?;
    #[cfg_attr(windows, allow(unused_variables))]
    let path = ChatWriter::path(&app.data_root, &guard).map_err(|error| error.to_string())?;
    #[cfg(not(unix))]
    return Err("resident writer exit could not be verified after restart".into());
    #[cfg(unix)]
    {
        if writer_group::alive(pid) {
            let observed = shell::blocking(move || Ok(writer_group::birth(pid))).await?;
            if observed.as_deref() != Some(expected.as_str())
                || !writer_group::stop_owned(pid).await
            {
                return Err("orphan resident process group exit could not be verified".into());
            }
        }
        if shell::blocking(move || ChatWriter::held(&path).map_err(|error| error.to_string()))
            .await?
        {
            return Err("orphan resident writer guard is still held".into());
        }
        Ok(())
    }
}

async fn clear_orphan_resident(
    app: &App,
    id: &str,
    record: &V,
    resident: &V,
) -> Result<(), String> {
    let guard =
        store::optional_text(resident, "guardTurnId").ok_or("missing resident writer guard")?;
    if let Some(workspace) = resident
        .get("workspaceWriter")
        .filter(|v| matches!(v, V::Object(_)))
    {
        let (root, facts) = (app.data_root.clone(), js::to_serde(workspace));
        if facts["sessionId"] != id {
            return Err("resident workspace scope mismatch".into());
        }
        shell::blocking(move || {
            let mut tasks = shell::task_store(&root)?;
            let workspace = facts["workspaceId"].as_str().ok_or("missing resident workspace")?;
            let lease = tasks.delivery_record("workspace:lease", workspace)?;
            let completion = if lease["state"] == "parked" {
                let turn = lease["lastParkedTurnId"].as_str().filter(|turn| !turn.is_empty());
                if let Some(turn) = turn {
                    let record = tasks.delivery_record("workspace:record", workspace)?;
                    let path = record["path"].as_str().ok_or("missing resident workspace path")?;
                    let mut completion = json!({"turnId":turn,"result":null});
                    match multicc_core::code_revision::observe_revision(std::path::Path::new(path), multicc_core::code_revision::DEFAULT_MAX_BYTES, multicc_core::code_revision::DEFAULT_MAX_FILES, 0) {
                        Ok(code) => { completion["code"] = json!({"repoId":code.repo_id,"head":code.head,"revision":code.revision,"dirty":code.dirty}); completion["error"] = Value::Null; }
                        Err(error) => completion["error"] = json!(error),
                    }
                    Some(completion)
                } else { None }
            } else { None };
            tasks.recover_stopped_chat_writer_with_completion(&facts, shell::now(), completion.as_ref())
        })
        .await?;
    }
    transition(
        app,
        id,
        record,
        json!({"action":"confirmResidentWriterExit",
        "pid":js::to_serde(resident.get("pid").unwrap_or(&V::Null)),
        "birth":js::to_serde(resident.get("birth").unwrap_or(&V::Null)),"guardTurnId":guard}),
    )
    .await?;
    remove_guard(app, &guard).await;
    Ok(())
}

/// Before execution-queue recovery, reap local groups whose prior turn can
/// be proven. Uncertain records remain fenced in the same session-work row.
pub(super) async fn recover(app: &App) -> Result<Vec<(String, Value)>, String> {
    let writers = scan_pending_writers(app).await?;
    let mut recovered = Vec::new();
    let mut fenced_sessions = HashSet::new();
    for (id, record, writer, resident) in writers {
        reap_session(
            app,
            &id,
            &record,
            &writer,
            &resident,
            &mut recovered,
            &mut fenced_sessions,
        )
        .await?;
    }
    finish_reap(app, &fenced_sessions, None).await;
    Ok(recovered)
}

/// Periodic counterpart of [`recover`] for a running gateway. Only sessions
/// that are NOT owned in memory by this gateway (no active turn, shell pump,
/// resident lane, or in-progress lifecycle section), whose pending/resident
/// writer holder is provably dead (no live pid or held guard flock on the
/// writer or its workspace lease), and whose lease stopped moving for longer
/// than [`DEAD_WRITER_MIN_AGE_MS`] are reaped. Live holders and fresh records
/// are left untouched and added to `fenced_sessions` so the reaper never races
/// the normal turn teardown window (including `finish()` + `writer.stop()`).
pub(super) async fn recover_dead(app: &App) -> Result<Vec<(String, Value)>, String> {
    let writers = scan_pending_writers(app).await?;
    let mut recovered = Vec::new();
    let mut fenced_sessions = app.native_chat.owned_session_ids().await;
    for (id, record, writer, resident) in writers {
        if fenced_sessions.contains(&id) {
            continue;
        }
        let Some(_lifecycle) = app.native_chat.try_lock_lifecycle(&id) else {
            fenced_sessions.insert(id);
            continue;
        };
        // Re-check after acquiring the lifecycle lock to eliminate TOCTOU races
        // with concurrent turn admission or shell::wake.
        if app.native_chat.is_in_memory_owned(&id).await {
            fenced_sessions.insert(id);
            continue;
        }
        if !holder_provably_dead(app, &writer, &resident).await {
            fenced_sessions.insert(id);
            continue;
        }
        reap_session(
            app,
            &id,
            &record,
            &writer,
            &resident,
            &mut recovered,
            &mut fenced_sessions,
        )
        .await?;
    }
    fenced_sessions.extend(app.native_chat.owned_session_ids().await);
    finish_reap(app, &fenced_sessions, Some(DEAD_WRITER_MIN_AGE_MS)).await;
    Ok(recovered)
}

async fn scan_pending_writers(app: &App) -> Result<Vec<(String, V, Option<V>, Option<V>)>, String> {
    let (root, records) = (app.data_root.clone(), app.session_records()?);
    shell::blocking(move || {
        let mut writers = Vec::new();
        for record in store::records(&records)? {
            let id = store::optional_text(&record, "id").ok_or("missing session id")?;
            let snapshot = question::read(&root, &id, &record)?;
            let writer = pending_writer(&snapshot.category).cloned();
            let resident = resident_writer(&snapshot.category).cloned();
            if writer.is_some() || resident.is_some() {
                writers.push((id, record, writer, resident));
            }
        }
        Ok(writers)
    })
    .await
}

#[allow(clippy::too_many_arguments)]
async fn reap_session(
    app: &App,
    id: &str,
    record: &V,
    writer: &Option<V>,
    resident: &Option<V>,
    recovered: &mut Vec<(String, Value)>,
    fenced_sessions: &mut HashSet<String>,
) -> Result<(), String> {
    if let Some(resident) = resident {
        if let Err(error) = stop_orphan_resident(app, resident).await {
            eprintln!("[multicc-gateway] resident writer recovery ({id}): {error}");
            fenced_sessions.insert(id.to_owned());
            return Ok(());
        }
    }
    if let Some(writer) = writer {
        match recover_writer(app, id, record, writer).await {
            Ok(Some(facts)) => recovered.push((id.to_owned(), facts)),
            Ok(None) => (),
            Err(error) => {
                eprintln!("[multicc-gateway] native chat writer recovery ({id}): {error}");
                fenced_sessions.insert(id.to_owned());
                return Ok(());
            }
        }
    }
    if let Some(resident) = resident {
        let (root, session, current_record) =
            (app.data_root.clone(), id.to_owned(), record.clone());
        let still_present = shell::blocking(move || {
            Ok(
                resident_writer(&question::read(&root, &session, &current_record)?.category)
                    .is_some(),
            )
        })
        .await?;
        if still_present {
            if let Err(error) = clear_orphan_resident(app, id, record, resident).await {
                eprintln!("[multicc-gateway] resident writer cleanup ({id}): {error}");
                fenced_sessions.insert(id.to_owned());
            }
        } else if let Some(guard) = store::optional_text(resident, "guardTurnId") {
            remove_guard(app, &guard).await;
        }
    }
    Ok(())
}

/// A pending/resident writer is reapable by [`recover_dead`] when no live
/// process or guard flock can still own it and its workspace lease stopped
/// moving long enough ago that the stop handshake and teardown had every
/// chance to finish. Anything uncertain returns false — the session stays
/// fenced instead of being recovered unsafely.
async fn holder_provably_dead(app: &App, writer: &Option<V>, resident: &Option<V>) -> bool {
    let now = shell::now();
    for holder in writer.iter().chain(resident.iter()) {
        // A live pid on the holder record itself still owns the fence: either
        // an in-flight turn or a stop still in progress.
        if let Some(pid) = holder_pid(holder) {
            if writer_group::alive(pid) {
                return false;
            }
        }
        // If the writer's flock guard is still held by any process, the turn
        // or its teardown is still live.
        if let Some(guard_turn) = store::optional_text(holder, "guardTurnId")
            .or_else(|| store::optional_text(holder, "turnId"))
        {
            if let Ok(path) = ChatWriter::path(&app.data_root, &guard_turn) {
                match shell::blocking(move || {
                    ChatWriter::held(&path).map_err(|error| error.to_string())
                })
                .await
                {
                    Ok(true) | Err(_) => return false,
                    Ok(false) => {}
                }
            }
        }
        let Some(workspace) = holder
            .get("workspaceWriter")
            .filter(|value| matches!(value, V::Object(_)))
        else {
            // Without a workspace lease there is no freshness signal; only a
            // writer whose stop was already initiated (and is not owned in
            // memory, checked by recover_dead under the lifecycle lock) may be
            // recovered.
            if store::text(holder, "transport") != "stopped" {
                return false;
            }
            continue;
        };
        let Some(workspace_id) = store::optional_text(workspace, "workspaceId") else {
            return false;
        };
        let root = app.data_root.clone();
        let lease = shell::blocking(move || {
            let tasks = shell::task_store(&root)?;
            tasks.delivery_record("workspace:lease", &workspace_id)
        })
        .await;
        let lease = match lease {
            Ok(lease) => lease,
            Err(_) => return false, // unreadable lease: stay fenced
        };
        if !workspace_lease_provably_stale(&lease, now) {
            return false;
        }
    }
    true
}

/// Checks whether a workspace lease record is provably stale for periodic
/// dead-writer reaping: no live PID and stationary for longer than
/// [`DEAD_WRITER_MIN_AGE_MS`]. Crucially, `transport == "stopped"` must NOT
/// bypass this age check because every normal task-shell turn sets
/// `transport = "stopped"` during `finish()` + `writer.stop()` teardown.
fn workspace_lease_provably_stale(lease: &Value, now: i64) -> bool {
    if let Some(pid) = lease.get("pid").and_then(parse_valid_pid) {
        if writer_group::alive(pid) {
            return false;
        }
    }
    let last_touch = lease
        .get("updatedAt")
        .and_then(Value::as_i64)
        .or_else(|| lease.get("acquiredAt").and_then(Value::as_i64));
    matches!(last_touch, Some(ts) if now.saturating_sub(ts) > DEAD_WRITER_MIN_AGE_MS)
}

fn holder_pid(holder: &V) -> Option<u32> {
    match holder.get("pid") {
        Some(V::Number(number))
            if *number >= 2.0 && number.fract() == 0.0 && *number <= i32::MAX as f64 =>
        {
            Some(*number as u32)
        }
        _ => None,
    }
}

async fn finish_reap(app: &App, fenced_sessions: &HashSet<String>, min_age_ms: Option<i64>) {
    let root = app.data_root.clone();
    let fenced = fenced_sessions.clone();
    if let Err(error) =
        shell::blocking(move || reclaim_orphan_workspace_leases(&root, &fenced, min_age_ms)).await
    {
        eprintln!("[multicc-gateway] orphan workspace lease reclaim failed: {error}");
    }
}

fn parse_valid_pid(value: &Value) -> Option<u32> {
    value
        .as_u64()
        .filter(|&pid| pid > 1)
        .and_then(|pid| u32::try_from(pid).ok())
}

/// Reclaim active `workspace:lease` records left behind by a prior host (for
/// example a pre-upgrade Node.js `stream` writer or a crash before
/// `nativeWriter` persistence) whose process/process-group is provably gone.
/// Never weakens writer fencing: any live PID, null-PID active writer,
/// unrecovered/live session in `fenced_sessions`, fresh lease (when
/// `min_age_ms` is set), or employee fence keeps the workspace pinned.
fn reclaim_orphan_workspace_leases(
    root: &Path,
    fenced_sessions: &HashSet<String>,
    min_age_ms: Option<i64>,
) -> Result<usize, String> {
    let mut tasks = shell::task_store(root)?;
    let raw = tasks.run(&json!({"op":"list","kind":"workspace:lease"}).to_string())?;
    let leases: Vec<Value> = serde_json::from_str(&raw).map_err(|error| error.to_string())?;
    let now = shell::now();
    let mut reclaimed = 0usize;
    for lease in leases {
        let state = lease["state"].as_str().unwrap_or("");
        if !matches!(
            state,
            "reserved" | "materializing" | "starting" | "running" | "parked" | "uncertain"
        ) {
            continue;
        }
        if let Some(min_age) = min_age_ms {
            let last_touch = lease["updatedAt"]
                .as_i64()
                .or_else(|| lease["acquiredAt"].as_i64());
            if last_touch.is_none_or(|ts| now.saturating_sub(ts) <= min_age) {
                continue;
            }
        }
        let workspace_id = lease["workspaceId"].as_str().unwrap_or("");
        let lease_id = lease["id"].as_str().unwrap_or("");
        let epoch = lease["epoch"].as_str().unwrap_or("");
        let session_id = lease["sessionId"].as_str().unwrap_or("");
        if workspace_id.is_empty()
            || lease_id.is_empty()
            || epoch.is_empty()
            || session_id.is_empty()
            || fenced_sessions.contains(session_id)
        {
            continue;
        }
        if !tasks
            .delivery_record("task-employee:session-fence", session_id)?
            .is_null()
            || !tasks
                .delivery_record("task-employee:workspace-fence", workspace_id)?
                .is_null()
        {
            continue;
        }
        if !lease["pid"].is_null() {
            let Some(pid) = parse_valid_pid(&lease["pid"]) else {
                continue;
            };
            if writer_group::process_or_group_alive(pid) {
                continue;
            }
        }
        let registry = tasks.writer_lease_list(&json!({"workspaceId": workspace_id}))?;
        let mut to_release: Vec<(String, String)> = Vec::new();
        let mut blocked = false;
        if !registry.is_null() {
            let Some(writers) = registry["writers"].as_object() else {
                continue;
            };
            let same_lease = registry["leaseId"] == lease["id"]
                && registry["generation"] == lease["generation"]
                && registry["sessionId"] == lease["sessionId"];
            for (writer_id, item) in writers {
                match item["state"].as_str() {
                    Some("released") => {}
                    Some("active") => {
                        if !same_lease {
                            blocked = true;
                            break;
                        }
                        let Some(pid) = parse_valid_pid(&item["pid"]) else {
                            blocked = true;
                            break;
                        };
                        if writer_group::process_or_group_alive(pid) {
                            blocked = true;
                            break;
                        }
                        let Some(kind) = item["kind"].as_str() else {
                            blocked = true;
                            break;
                        };
                        to_release.push((writer_id.clone(), kind.to_owned()));
                    }
                    _ => {
                        blocked = true;
                        break;
                    }
                }
            }
        }
        if blocked {
            continue;
        }
        if to_release.is_empty()
            && lease["pid"].is_null()
            && !matches!(state, "reserved" | "materializing")
        {
            continue;
        }
        let mut release_failed = false;
        for (writer_id, writer_kind) in &to_release {
            if let Err(error) = tasks.writer_lease_release(&json!({
                "workspaceId": workspace_id,
                "leaseId": lease_id,
                "sessionId": session_id,
                "epoch": epoch,
                "generation": lease["generation"],
                "writerId": writer_id,
                "writerKind": writer_kind,
            })) {
                eprintln!(
                    "[multicc-gateway] orphan writer lease release failed ({workspace_id}/{writer_id}): {error}"
                );
                release_failed = true;
                break;
            }
        }
        if release_failed {
            continue;
        }
        match tasks.workspace_transition(&json!({
            "workspaceId": workspace_id,
            "leaseId": lease_id,
            "epoch": epoch,
            "state": "released",
            "now": shell::now(),
            "fields": {
                "materializing": false,
                "reason": "reclaimed_orphan_lease_on_boot"
            }
        })) {
            Ok(_) => {
                reclaimed += 1;
                eprintln!(
                    "[multicc-gateway] reclaimed orphan workspace lease {workspace_id} (session {session_id}, state {state})"
                );
            }
            Err(error) => {
                eprintln!(
                    "[multicc-gateway] orphan workspace lease release failed ({workspace_id}): {error}"
                );
            }
        }
    }
    Ok(reclaimed)
}

pub(super) async fn codex_event(
    app: &App,
    id: &str,
    session: &Mutex<Session>,
    turn: &str,
    event: codex::Event,
) -> Result<ControlFlow<()>, String> {
    match event {
        codex::Event::Thread(thread) => {
            remember_codex_thread(app, id, session, turn, thread).await?;
        }
        codex::Event::Frame(frame) => return Ok(codex_frame(app, id, session, turn, frame).await),
        codex::Event::Frames(frames) => {
            for frame in frames {
                if codex_frame(app, id, session, turn, frame).await.is_break() {
                    return Ok(ControlFlow::Break(()));
                }
            }
        }
    }
    Ok(ControlFlow::Continue(()))
}

async fn codex_frame(
    app: &App,
    id: &str,
    session: &Mutex<Session>,
    turn: &str,
    frame: Value,
) -> ControlFlow<()> {
    if frame["type"] != "user_input_signal" {
        observe(&app.native_chat, id, session, turn, frame).await;
        return ControlFlow::Continue(());
    }

    // The question owner takes the session lock and publishes the durable
    // notification itself. A provider question stops the runner only after that write.
    match question_delivery::provider_signal(app, id, turn, js::from_serde(&frame)).await {
        Ok(saved) if saved["ok"] == true => return ControlFlow::Break(()),
        Err(error) if error["code"] == "turn_not_active" => return ControlFlow::Continue(()),
        _ => {}
    }
    if let Some(fallback) = frame["fallbackText"]
        .as_str()
        .filter(|text| !text.is_empty())
    {
        // observe checks that this turn is still active before publishing.
        observe(
            &app.native_chat,
            id,
            session,
            turn,
            json!({
                "type":"stream_event",
                "event":{"type":"content_block_delta","index":0,
                    "delta":{"type":"text_delta","text":fallback}},
            }),
        )
        .await;
    }
    ControlFlow::Continue(())
}

enum RelayEvent {
    Claude(Value),
    Codex(codex::Event),
}

#[derive(Default)]
struct RelayOutput {
    codex: codex::Decoder,
    terminal: Option<Outcome>,
}

impl RelayOutput {
    fn receive(
        &mut self,
        cli: RelayCli,
        line: &str,
        secrets: &Secrets,
    ) -> Result<Option<RelayEvent>, String> {
        if self.terminal.is_some() {
            return Ok(None);
        }
        let line = multicc_core::provider_scrub_json::scrub_json(line, secrets)?;
        let frame: Value = serde_json::from_str(&line).map_err(|error| error.to_string())?;
        match cli {
            RelayCli::Claude if chat_turn_host::is_turn_result(&frame) => {
                self.terminal = Some(chat_turn_host::result_outcome(frame));
                Ok(None)
            }
            RelayCli::Claude => Ok(Some(RelayEvent::Claude(frame))),
            RelayCli::Codex => match self.codex.decode_relay(frame) {
                Ok(event) => Ok(event.map(RelayEvent::Codex)),
                Err(outcome) => {
                    self.terminal = Some(outcome);
                    Ok(None)
                }
            },
            RelayCli::Agy => Err("unsupported chat relay CLI".into()),
        }
    }
}

#[allow(clippy::too_many_arguments)]
// relay wiring passes the full session context in one hop
pub(super) async fn run_relay(
    app: &App,
    id: &str,
    session: &Mutex<Session>,
    turn_id: &str,
    attempt_id: &str,
    turn: RelayTurn<'_>,
    router: Option<LocalRouterConfig>,
    cancel: oneshot::Receiver<()>,
    starting: impl std::future::Future<Output = Result<(), String>>,
) -> RunResult {
    let cli = turn.cli;
    let secrets = normalize_secrets(
        std::iter::once(turn.token)
            .chain(router.iter().map(|config| config.capability.as_str()))
            .map(JsString::from_rust_str),
    );
    let mut output = RelayOutput::default();
    let writer_turn = RelayWriterTurn::new(turn_id, attempt_id);
    let (result, writer_stopped) = run_bound_relay_turn(
        turn,
        router,
        &writer_turn,
        Some(&app.data_root),
        async {
            let _ = cancel.await;
        },
        |line| {
            let event = output.receive(cli, &line, &secrets);
            async move {
                match event? {
                    Some(RelayEvent::Claude(frame)) => {
                        observe(&app.native_chat, id, session, turn_id, frame).await;
                        Ok(ControlFlow::Continue(()))
                    }
                    Some(RelayEvent::Codex(event)) => {
                        codex_event(app, id, session, turn_id, event).await
                    }
                    None => Ok(ControlFlow::Continue(())),
                }
            }
        },
        starting,
    )
    .await;
    let outcome = match result {
        Err(RelayTurnError::Cancelled) => Outcome::Cancelled,
        Err(RelayTurnError::Failed(error)) => Outcome::Failed(error),
        Err(RelayTurnError::DisconnectedAfterResult) => {
            Outcome::Failed("remote CLI disconnected before exit was confirmed".into())
        }
        Ok(RelayCompletion::WaitingForUser) => Outcome::WaitingForUser,
        Ok(RelayCompletion::Exited(code)) => match output.terminal {
            Some(Outcome::Result(event))
                if code != 0 && chat_turn_host::completed_result(&event) =>
            {
                Outcome::Failed(format!("remote CLI exited with code {code}"))
            }
            Some(outcome) => outcome,
            None => Outcome::Failed(format!(
                "remote CLI exited with code {code} before returning a result"
            )),
        },
    };
    RunResult {
        outcome,
        writer_stopped,
    }
}

pub(super) fn publish_unverified(app: &App, id: &str, error: &str) {
    app.native_chat
        .publish(id, error_frame("writer_stop_unverified", error), false);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn wait_for_writer_release_respects_fencing_and_grace_window() {
        let nonce = multicc_core::random_id::random_uuid_v4().expect("nonce");
        let root = std::env::temp_dir().join(format!("multicc-writer-grace-{nonce}"));
        std::fs::create_dir_all(&root).expect("create root");
        let path = ChatWriter::path(&root, "turn_grace_test").expect("writer path");

        // Unlocked guard passes immediately even with zero grace.
        assert!(wait_for_writer_release(&path, Duration::ZERO)
            .await
            .expect("unlocked check"));

        // While held, zero grace and short grace both refuse release (fencing preserved).
        let guard = ChatWriter::acquire(&path).expect("acquire guard");
        assert!(!wait_for_writer_release(&path, Duration::ZERO)
            .await
            .expect("zero grace check"));
        assert!(!wait_for_writer_release(&path, Duration::from_millis(150))
            .await
            .expect("short grace check"));

        // Dropping the guard asynchronously during the grace window succeeds.
        let releaser = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            drop(guard);
        });
        assert!(wait_for_writer_release(&path, Duration::from_secs(2))
            .await
            .expect("grace release check"));
        releaser.await.expect("releaser join");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn reclaim_orphan_workspace_leases_reaps_dead_legacy_and_keeps_live_or_null_fenced() {
        let nonce = multicc_core::random_id::random_uuid_v4().expect("nonce");
        let root = std::env::temp_dir().join(format!("multicc-orphan-lease-{nonce}"));
        std::fs::create_dir_all(&root).expect("create root");
        let mut tasks = shell::task_store(&root).expect("open task store");

        // Spawn and reap a short-lived child to get a guaranteed-dead PID.
        let mut child = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg("exit 0")
            .spawn()
            .expect("spawn short-lived child");
        let dead_pid = child.id();
        let _ = child.wait();
        let live_pid = std::process::id();

        let put_lease = |tasks: &mut multicc_core::task_store::TaskStore,
                         ws: &str,
                         sess: &str,
                         state: &str,
                         pid: Value,
                         writer: Option<(Value, &str)>| {
            let lease_id = format!("lease-{ws}");
            let op_id = format!("op-{ws}");
            let lease = json!({
                "id": lease_id,
                "workspaceId": ws,
                "sessionId": sess,
                "requestId": format!("req-{ws}"),
                "operationId": op_id,
                "epoch": "old-epoch",
                "state": state,
                "generation": 1,
                "pid": pid,
                "materializing": false,
                "acquiredAt": 1000
            });
            tasks
                .run(
                    &json!({"op":"set","kind":"workspace:lease","id":ws,"body":lease.to_string()})
                        .to_string(),
                )
                .expect("set lease");
            tasks
                .run(&json!({"op":"set","kind":"workspace:operation","id":op_id,"body":lease.to_string()}).to_string())
                .expect("set operation");
            if let Some((wpid, kind)) = writer {
                let reg = json!({
                    "leaseId": lease_id,
                    "epoch": "old-epoch",
                    "generation": 1,
                    "sessionId": sess,
                    "writers": {
                        "writer-1": { "state": "active", "kind": kind, "pid": wpid }
                    }
                });
                tasks
                    .run(&json!({"op":"set","kind":"workspace:writer-leases","id":ws,"body":reg.to_string()}).to_string())
                    .expect("set writer-leases");
            }
        };

        // 1. Dead legacy Node.js "stream" writer -> must be reclaimed.
        put_lease(
            &mut tasks,
            "ws_dead_legacy",
            "sess-dead",
            "running",
            json!(dead_pid),
            Some((json!(dead_pid), "stream")),
        );
        // 2. Orphan "reserved" lease with no writer -> must be reclaimed.
        put_lease(
            &mut tasks,
            "ws_reserved_orphan",
            "sess-reserved",
            "reserved",
            Value::Null,
            None,
        );
        // 3. Live PID writer -> must stay fenced.
        put_lease(
            &mut tasks,
            "ws_live",
            "sess-live",
            "running",
            json!(live_pid),
            Some((json!(live_pid), "session")),
        );
        // 4. Active writer with null PID (remote / unannotated) -> must stay fenced.
        put_lease(
            &mut tasks,
            "ws_null_pid",
            "sess-null",
            "running",
            Value::Null,
            Some((Value::Null, "session")),
        );
        // 5. Dead PID but session is in fenced_sessions -> must stay fenced.
        put_lease(
            &mut tasks,
            "ws_fenced_sess",
            "sess-fenced",
            "running",
            json!(dead_pid),
            Some((json!(dead_pid), "session")),
        );
        drop(tasks);

        let mut fenced = HashSet::new();
        fenced.insert("sess-fenced".to_owned());
        let reclaimed = reclaim_orphan_workspace_leases(&root, &fenced, None).expect("reclaim");
        assert_eq!(reclaimed, 2);

        let tasks = shell::task_store(&root).expect("reopen task store");
        assert_eq!(
            tasks
                .delivery_record("workspace:lease", "ws_dead_legacy")
                .unwrap()["state"],
            "released"
        );
        assert_eq!(
            tasks
                .writer_lease_list(&json!({"workspaceId":"ws_dead_legacy"}))
                .unwrap()["writers"]["writer-1"]["state"],
            "released"
        );
        assert_eq!(
            tasks
                .delivery_record("workspace:lease", "ws_reserved_orphan")
                .unwrap()["state"],
            "released"
        );
        assert_eq!(
            tasks.delivery_record("workspace:lease", "ws_live").unwrap()["state"],
            "running"
        );
        assert_eq!(
            tasks
                .delivery_record("workspace:lease", "ws_null_pid")
                .unwrap()["state"],
            "running"
        );
        assert_eq!(
            tasks
                .delivery_record("workspace:lease", "ws_fenced_sess")
                .unwrap()["state"],
            "running"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn periodic_reaper_skips_fresh_leases_even_with_dead_pid() {
        let nonce = multicc_core::random_id::random_uuid_v4().expect("nonce");
        let root = std::env::temp_dir().join(format!("multicc-periodic-reaper-{nonce}"));
        std::fs::create_dir_all(&root).expect("create root");
        let mut tasks = shell::task_store(&root).expect("open task store");

        let mut child = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg("exit 0")
            .spawn()
            .expect("spawn short-lived child");
        let dead_pid = child.id();
        let _ = child.wait();

        let now = shell::now();
        // Fresh lease (just created 5s ago) — simulates a turn in normal
        // `finish()` / `writer.stop()` teardown after the CLI process exited.
        let fresh_lease = json!({
            "id": "lease-fresh",
            "workspaceId": "ws_fresh",
            "sessionId": "sess-fresh",
            "requestId": "req-fresh",
            "operationId": "op-fresh",
            "epoch": "e1",
            "state": "running",
            "generation": 1,
            "pid": dead_pid,
            "materializing": false,
            "acquiredAt": now - 5_000,
            "updatedAt": now - 5_000,
        });
        assert!(
            !workspace_lease_provably_stale(&fresh_lease, now),
            "fresh lease must not be considered provably stale"
        );
        // Stale lease (older than DEAD_WRITER_MIN_AGE_MS with dead PID).
        let stale_lease = json!({
            "id": "lease-stale",
            "workspaceId": "ws_stale",
            "sessionId": "sess-stale",
            "requestId": "req-stale",
            "operationId": "op-stale",
            "epoch": "e2",
            "state": "reserved",
            "generation": 1,
            "pid": Value::Null,
            "materializing": false,
            "acquiredAt": now - DEAD_WRITER_MIN_AGE_MS - 60_000,
            "updatedAt": now - DEAD_WRITER_MIN_AGE_MS - 60_000,
        });
        assert!(
            workspace_lease_provably_stale(&stale_lease, now),
            "lease stationary longer than DEAD_WRITER_MIN_AGE_MS with no live pid is stale"
        );

        for (ws, op, lease) in [
            ("ws_fresh", "op-fresh", &fresh_lease),
            ("ws_stale", "op-stale", &stale_lease),
        ] {
            tasks
                .run(
                    &json!({"op":"set","kind":"workspace:lease","id":ws,"body":lease.to_string()})
                        .to_string(),
                )
                .expect("set lease");
            tasks
                .run(
                    &json!({"op":"set","kind":"workspace:operation","id":op,"body":lease.to_string()})
                        .to_string(),
                )
                .expect("set op");
        }
        drop(tasks);

        let reclaimed =
            reclaim_orphan_workspace_leases(&root, &HashSet::new(), Some(DEAD_WRITER_MIN_AGE_MS))
                .expect("periodic reclaim");
        assert_eq!(reclaimed, 1, "only stale orphan lease should be reclaimed");

        let tasks = shell::task_store(&root).expect("reopen task store");
        assert_eq!(
            tasks
                .delivery_record("workspace:lease", "ws_fresh")
                .unwrap()["state"],
            "running",
            "fresh lease must stay untouched during periodic reclaim"
        );
        assert_eq!(
            tasks
                .delivery_record("workspace:lease", "ws_stale")
                .unwrap()["state"],
            "released",
            "stale orphan lease must be reclaimed"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}

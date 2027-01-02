//! HTTP management operations on the native WebSocket session owner.
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

use multicc_core::{
    chat_history_file, chat_ws_control,
    js::{self, JsString, JsValue as V},
    orchestration_store, quota_guard,
    session_records::{self, MutationError, RecordTables, SessionRecords},
    task_state_reconcile, ws_admission,
};
use serde_json::{json, Value};
use tokio::sync::{Mutex, MutexGuard, OwnedMutexGuard};

use super::{shell, store, value, Host, Session};
use crate::app::{now_ms, App};

const CHAT_SCOPE_FIELDS: &[&str] = &["dirId", "taskBoundTaskId", "workspaceOwnerSessionId"];

pub(crate) async fn read_record(app: &App, id: &str) -> Result<Value, String> {
    let records = app.session_records()?;
    let id = JsString::from(id);
    shell::blocking(move || {
        records.read(|tables| tables.sessions.get(&id).map_or(Value::Null, js::to_serde))
    })
    .await
}

pub(super) async fn snapshot_records(app: &App) -> Result<Vec<V>, String> {
    let records = app.session_records()?;
    shell::blocking(move || records.read(|tables| tables.sessions.values().cloned().collect()))
        .await
}

pub(super) enum ChatAdmission {
    Accepted { record: V, permission: String },
    Refused(Vec<ws_admission::Step>),
    OpenError(V),
}

/// Use the authorization facts already collected by the socket owner. The
/// caller checks the initial authorization plan before reading any session data.
pub(super) async fn admit_chat(
    app: &App,
    id: &str,
    facts: &mut ws_admission::Facts,
) -> Result<ChatAdmission, String> {
    let records = app.session_records()?;
    let key = JsString::from(id);
    let record =
        shell::blocking(move || records.read(|tables| tables.sessions.get(&key).cloned())).await?;
    facts.session_internal_slot = record
        .as_ref()
        .is_some_and(|record| record.get("taskExecutionSlot") == Some(&V::Bool(true)));
    let steps = ws_admission::plan(facts);
    if !steps.contains(&ws_admission::Step::Accept) {
        return Ok(ChatAdmission::Refused(steps));
    }
    let kind = record
        .as_ref()
        .and_then(|record| record.get("kind"))
        .unwrap_or(&V::Undefined);
    if let Some(error) = chat_ws_control::open_session_error(
        id,
        record.is_some(),
        facts.session_internal_slot,
        kind,
        None,
    ) {
        return Ok(ChatAdmission::OpenError(error));
    }
    let permission = steps
        .into_iter()
        .find_map(|step| match step {
            ws_admission::Step::SharePermission(permission) => permission,
            _ => None,
        })
        .unwrap_or_default();
    Ok(ChatAdmission::Accepted {
        record: record.ok_or("session not found")?,
        permission,
    })
}

pub(crate) async fn read_records(app: &App) -> Result<Value, String> {
    Ok(Value::Array(
        snapshot_records(app)
            .await?
            .iter()
            .map(js::to_serde)
            .collect(),
    ))
}

pub(crate) async fn read_directory(app: &App, id: &str) -> Result<Value, String> {
    let records = app.session_records()?;
    let id = JsString::from(id);
    shell::blocking(move || {
        records.read(|tables| {
            tables
                .directories
                .get(&id)
                .map_or(Value::Null, js::to_serde)
        })
    })
    .await
}

/// The caller may already hold the per-session lifecycle gate. Cold loading
/// only takes the records lock and releases it before returning live state.
pub(super) async fn load_chat(app: &App, id: &str) -> Result<Arc<Mutex<Session>>, String> {
    check_id(id)?;
    let host = Arc::clone(&app.native_chat);
    if let Some(state) = loaded(&host, id).await {
        return Ok(state);
    }
    let records = app.session_records()?;
    let (root, home, package, id) = (
        app.data_root.clone(),
        app.home_dir.clone(),
        app.package_root.clone(),
        id.to_owned(),
    );
    // Keep the records lock from registration through publication or cleanup,
    // even when the requesting socket disconnects during the blocking read.
    tokio::spawn(async move {
        let _records = Arc::clone(&host.records).lock_owned().await;
        let entry = host
            .sessions
            .lock()
            .await
            .entry(id.clone())
            .or_default()
            .clone();
        let load_id = id.clone();
        let result = entry
            .get_or_try_init(|| async move {
                shell::blocking(move || {
                    let stored = store::restore(&records, &root, &home, &package, &load_id)?;
                    let pending_checkpoint = super::history::pending_checkpoint(&stored.record)
                        .and_then(|handoff| handoff.get("id"));
                    let native_started = (store::is_claude(&stored.record)
                        && multicc_core::missing_resume_recovery::has_native_transcript(
                            &stored.native_id,
                        ))
                        || stored.messages.iter().any(|row| {
                            super::is_role(row, "assistant")
                                && pending_checkpoint.is_none_or(|checkpoint| {
                                    row.get("contextCheckpointId") == Some(checkpoint)
                                })
                                && ["_interim", "partial", "error", "inherited"]
                                    .iter()
                                    .all(|key| !js::truthy_opt(row.get(key)))
                        });
                    Ok(Arc::new(Mutex::new(Session {
                        stored,
                        native_started,
                        active: None,
                        shell_worker: false,
                        last_activity: None,
                        lifecycle_busy: Arc::new(AtomicBool::new(false)),
                        resident_claude: None,
                        last_queue_snapshot: None,
                    })))
                })
                .await
            })
            .await
            .cloned();
        if result.is_err() {
            let mut sessions = host.sessions.lock().await;
            if sessions
                .get(&id)
                .is_some_and(|current| Arc::ptr_eq(current, &entry))
            {
                sessions.remove(&id);
            }
        }
        result
    })
    .await
    .map_err(|error| error.to_string())?
}

fn ensure_chat(record: &V) -> Result<(), String> {
    if !store::public_chat(record) {
        return Err("session not found".into());
    }
    Ok(())
}

fn thread(record: &V) -> String {
    store::optional_text(record, "cliSessionId")
        .or_else(|| store::optional_text(record, "_streamSessionId"))
        .unwrap_or_default()
}

pub(crate) async fn write_records<T: Send + 'static>(
    app: &App,
    write: impl FnOnce(&SessionRecords) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let host = app.native_chat.clone();
    let records = app.session_records()?;
    tokio::spawn(async move {
        let _guard = host.records.lock().await;
        shell::blocking(move || write(&records)).await
    })
    .await
    .map_err(|error| error.to_string())?
}

/// Commit field changes through the shared owner. An online writer holds the
/// live session lock before Host.records and refreshes it with the returned row.
pub(crate) fn update_fields(
    records: &SessionRecords,
    id: &str,
    edit: impl FnOnce(&mut V),
) -> Result<V, String> {
    transact_session(records, "session", id, |tables| {
        let record = editable(tables, id)?;
        edit(record);
        Ok(record.clone())
    })
}

pub(crate) async fn read_history(app: &App, id: &str) -> Result<Vec<V>, String> {
    check_id(id)?;
    let path = chat_history_file::transcript_path(&app.data_root.join("chat_history"), id);
    let id = id.to_owned();
    shell::blocking(move || store::read_messages(&path, &id)).await
}

pub(crate) async fn live(app: &App, id: &str) -> Value {
    let state = loaded(&app.native_chat, id).await;
    let (streaming, working, activity, resident) = match state {
        Some(state) => {
            let state = state.lock().await;
            (
                state.active.is_some(),
                state.shell_worker,
                state.last_activity,
                state
                    .resident_claude
                    .as_ref()
                    .is_some_and(|resident| resident.lane.alive()),
            )
        }
        None => (false, false, None, false),
    };
    let clients = app.native_chat.hub.client_count(id);
    json!({"exists":streaming || working || resident || clients > 0,"streaming":streaming,"resident":resident,
        "working":working,"clients":clients,"lastActivity":activity})
}

pub(crate) async fn task_state(app: &App, id: &str) -> Result<Value, String> {
    let (root, id) = (app.data_root.clone(), id.to_owned());
    let records = app.session_records()?;
    shell::blocking(move || {
        let record = records
            .read(|tables| tables.sessions.get(&JsString::from(id.as_str())).cloned())?
            .ok_or("session not found")?;
        let snapshot = super::question::read(&root, &id, &record)?;
        let persisted = record.get("taskState").map(js::to_serde);
        let category_serde = js::to_serde(&snapshot.category);
        let schedule =
            orchestration_store::session_schedule_truth(&root.join("orchestration.sqlite"), &id)
                .ok()
                .flatten();
        let reconciled = task_state_reconcile::reconcile_task_state(
            persisted.as_ref(),
            schedule.as_ref(),
            Some(&category_serde),
            false,
            None,
        );
        let mut state = js::to_serde(&session_records::task_state_defaults());
        if let Some(target) = state.as_object_mut() {
            if let Some(fields) = category_serde.as_object() {
                target.extend(fields.clone());
            }
            if let Some(fields) = reconciled.as_object() {
                target.extend(fields.clone());
            }
        }
        state["pendingUserInput"] = js::to_serde(&snapshot.pending);
        Ok(state)
    })
    .await
}

/// Adopt using the same TaskStore and board projection as boot-time adoption.
pub(crate) async fn adopt_first_task(app: &App, id: &str, dir: Value) -> Result<Value, String> {
    let (root, session_id) = (app.data_root.clone(), id.to_owned());
    let records = app.session_records()?;
    shell::blocking(move || {
        use multicc_core::task_domain::{normalize, repository};
        let record = records
            .read(|tables| {
                tables
                    .sessions
                    .get(&JsString::from(session_id.as_str()))
                    .cloned()
            })?
            .ok_or("session not found")?;
        let file = root.join("task_board.json");
        let mut board = repository::read_board_snapshot(&file)?;
        if board.is_null() {
            board = normalize::empty();
        }
        let facts = shell::adoption_facts(&root, &session_id, &record, &board)?;
        let mut tasks = shell::task_store(&root)?;
        let task = tasks.adopt_first_task(&facts, &dir)?;
        let task_id = task["id"].as_str().ok_or("missing task id")?;
        super::first_tasks::index(&file, &mut board, &task)?;
        tasks.mark_first_task_indexed(task_id, &session_id)?;
        Ok(task)
    })
    .await
}

pub(crate) fn check_id(id: &str) -> Result<(), String> {
    if id.is_empty()
        || id == "."
        || id == ".."
        || chat_history_file::safe_stem(id.encode_utf16()) != id
    {
        return Err("invalid session id".into());
    }
    Ok(())
}

async fn loaded(host: &Host, id: &str) -> Option<Arc<Mutex<Session>>> {
    host.sessions.lock().await.get(id)?.get().cloned()
}

pub(super) struct LockedSession<'a> {
    _records: MutexGuard<'a, ()>,
    pub(super) live: Option<OwnedMutexGuard<Session>>,
}

pub(super) async fn lock_session<'a>(host: &'a Host, id: &str) -> LockedSession<'a> {
    loop {
        let found = loaded(host, id).await;
        let live = match &found {
            Some(state) => Some(state.clone().lock_owned().await),
            None => None,
        };
        let records = host.records.lock().await;
        let current = loaded(host, id).await;
        // If a connect or deletion replaced the cell while waiting for the
        // writer, reacquire the right live lock before touching the record.
        let same = match (&found, &current) {
            (None, None) => true,
            (Some(found), Some(current)) => Arc::ptr_eq(found, current),
            _ => false,
        };
        if same {
            return LockedSession {
                _records: records,
                live,
            };
        }
    }
}

#[derive(Clone)]
pub(crate) struct PausedSession(Arc<PauseGuard>);

struct PauseGuard {
    id: String,
    busy: Option<Arc<AtomicBool>>,
    _lifecycle: OwnedMutexGuard<()>,
}

impl PausedSession {
    fn check_id(&self, id: &str) -> Result<(), String> {
        if self.0.id == id {
            Ok(())
        } else {
            Err("session pause does not match session".into())
        }
    }
}

impl Drop for PauseGuard {
    fn drop(&mut self) {
        if let Some(busy) = &self.busy {
            busy.store(false, Ordering::Release);
        }
    }
}

fn check_pause(state: Option<&Session>, pause: Option<&PausedSession>) -> Result<(), String> {
    let Some(state) = state else { return Ok(()) };
    if removed(state) {
        return Err("session not found".into());
    }
    let owns_pause = pause
        .and_then(|p| p.0.busy.as_ref())
        .is_some_and(|busy| Arc::ptr_eq(&state.lifecycle_busy, busy));
    if !available(state) && !owns_pause {
        return Err("session is still active".into());
    }
    Ok(())
}

pub(super) fn available(state: &Session) -> bool {
    !removed(state) && !state.lifecycle_busy.load(Ordering::Acquire)
}

/// Install the committed snapshot while the caller still holds the live lock.
pub(super) async fn refresh_live(state: &mut Session, record: V, cwd: Option<PathBuf>) {
    if let Some(cwd) = cwd {
        state.stored.cwd = cwd;
    }
    let native_id = thread(&record);
    if state.stored.native_id != native_id {
        state.native_started =
            if !native_id.is_empty() && store::public_chat(&record) && store::is_claude(&record) {
                let probe_id = native_id.clone();
                tokio::task::spawn_blocking(move || {
                    multicc_core::missing_resume_recovery::has_native_transcript(&probe_id)
                })
                .await
                .unwrap_or(false)
            } else {
                false
            };
        state.stored.native_id = native_id;
    }
    state.stored.record = record;
}

/// The caller holds Host.records and the live session lock, if one exists.
pub(super) async fn retire_deleted_session(host: &Host, id: &str, state: Option<&mut Session>) {
    if let Some(state) = state {
        refresh_live(state, V::Null, None).await;
    }
    host.sessions.lock().await.remove(id);
    host.publish(
        id,
        value(json!({"type":"session_deleted","sessionId":id})),
        false,
    );
    host.hub.disconnect(id, 1000, "session_deleted");
}

pub(crate) async fn change_record(
    app: &App,
    id: &str,
    edit: impl FnOnce(&mut Value, bool) -> Result<(), String> + Send + 'static,
) -> Result<Value, String> {
    change_record_with(app, id, None, false, false, edit)
        .await
        .map(|(record, ())| record)
}

/// Like [`change_record`], but may also edit task-execution-slot records.
/// Only provider detach uses this: a slot's lane is ordinary saved config,
/// and force delete must be able to clear it while the slot is idle. The
/// closure still receives the busy flag and refuses active slots itself.
pub(crate) async fn change_internal_slot_record(
    app: &App,
    id: &str,
    edit: impl FnOnce(&mut Value, bool) -> Result<(), String> + Send + 'static,
) -> Result<Value, String> {
    change_record_with(app, id, None, false, true, edit)
        .await
        .map(|(record, ())| record)
}

pub(crate) async fn change_restored_workspace(
    app: &App,
    id: &str,
    pause: &PausedSession,
    edit: impl FnOnce(&RecordTables, &mut Value, bool) -> Result<(), String> + Send + 'static,
) -> Result<Value, String> {
    change_record_in_tables(app, id, Some(pause.clone()), true, false, edit)
        .await
        .map(|(record, ())| record)
}

pub(crate) async fn change_paused(
    app: &App,
    id: &str,
    pause: &PausedSession,
    edit: impl FnOnce(&mut Value, bool) -> Result<(), String> + Send + 'static,
) -> Result<Value, String> {
    change_record_with(app, id, Some(pause.clone()), false, false, edit)
        .await
        .map(|(record, ())| record)
}

async fn change_record_with<T: Send + 'static>(
    app: &App,
    id: &str,
    pause: Option<PausedSession>,
    restored_workspace: bool,
    allow_internal_slot: bool,
    edit: impl FnOnce(&mut Value, bool) -> Result<T, String> + Send + 'static,
) -> Result<(Value, T), String> {
    change_record_in_tables(
        app,
        id,
        pause,
        restored_workspace,
        allow_internal_slot,
        move |_, row, busy| edit(row, busy),
    )
    .await
}

pub(crate) async fn change_task_link(
    app: &App,
    id: &str,
    edit: impl FnOnce(&RecordTables, &mut Value) -> Result<bool, String> + Send + 'static,
) -> Result<bool, String> {
    change_record_in_tables(app, id, None, false, false, move |tables, row, busy| {
        let changed = edit(tables, row)?;
        if changed && busy {
            return Err("session is still active".into());
        }
        Ok(changed)
    })
    .await
    .map(|(_, changed)| changed)
}

async fn change_record_in_tables<T: Send + 'static>(
    app: &App,
    id: &str,
    pause: Option<PausedSession>,
    restored_workspace: bool,
    allow_internal_slot: bool,
    edit: impl FnOnce(&RecordTables, &mut Value, bool) -> Result<T, String> + Send + 'static,
) -> Result<(Value, T), String> {
    let records = app.session_records()?;
    let host = app.native_chat.clone();
    let (root, home, package) = (
        app.data_root.clone(),
        app.home_dir.clone(),
        app.package_root.clone(),
    );
    let id = id.to_owned();
    // Keep the durable write and the corresponding live refresh in one task.
    // Dropping a request after it begins committing does not cancel this task.
    tokio::spawn(async move {
        let _lifecycle = match pause.as_ref() {
            Some(pause) => {
                pause.check_id(&id)?;
                None
            }
            None => Some(host.lock_lifecycle(&id).await),
        };
        let mut locked = lock_session(&host, &id).await;
        check_pause(locked.live.as_deref(), pause.as_ref())?;
        let busy = locked
            .live
            .as_ref()
            .is_some_and(|s| s.active.is_some() || s.shell_worker);
        let session = id.clone();
        let (previous, updated, cwd, result) = shell::blocking(move || {
            transact_session(&records, "http.session-profile", &session, |tables| {
                let original = js::to_serde(editable_row(tables, &session, allow_internal_slot)?);
                let mut changed = original.clone();
                let result = edit(tables, &mut changed, busy)?;
                let move_workspace = restored_workspace
                    || ["cwd", "worktreePath", "workspaceState", "dirId"]
                        .iter()
                        .any(|key| original.get(*key) != changed.get(*key));
                if move_workspace {
                    let dir = changed["dirId"].as_str().filter(|dir| !dir.is_empty());
                    if dir.is_some_and(|dir| tables.directories.get(&JsString::from(dir)).is_none())
                    {
                        return Err("directory not found".into());
                    }
                }
                let row = editable_row(tables, &session, allow_internal_slot)?;
                merge_changes(row, &original, &changed)?;
                let cwd = if move_workspace {
                    Some(store::resolve_cwd(row, &root, &home, &package, &session)?)
                } else {
                    None
                };
                Ok((original, row.clone(), cwd, result))
            })
        })
        .await?;
        if let Some(state) = locked.live.as_mut() {
            refresh_live(state, updated.clone(), cwd).await;
        }
        let view = js::to_serde(&updated);
        if restored_workspace
            || [
                "cliSessionId",
                "_streamSessionId",
                "dirId",
                "worktreePath",
                "taskBoundTaskId",
                "workspaceOwnerSessionId",
            ]
            .iter()
            .any(|field| previous[*field] != view[*field])
        {
            host.hub.clear_replay(&id);
        }
        publish_profile_change(&host, &id, &previous, &view);
        Ok((view, result))
    })
    .await
    .map_err(|e| e.to_string())?
}

fn editable<'a>(tables: &'a mut RecordTables, id: &str) -> Result<&'a mut V, String> {
    editable_row(tables, id, false)
}

/// Task-execution slots are internal records hidden from the profile-edit
/// path; provider detach passes `allow_internal_slot` to clear a slot's lane
/// while it is idle (the closure refuses busy slots itself).
fn editable_row<'a>(
    tables: &'a mut RecordTables,
    id: &str,
    allow_internal_slot: bool,
) -> Result<&'a mut V, String> {
    let row = tables
        .sessions
        .get_mut(&JsString::from(id))
        .ok_or("session not found")?;
    if !allow_internal_slot && row.get("taskExecutionSlot") == Some(&V::Bool(true)) {
        return Err("session not found".into());
    }
    Ok(row)
}

fn merge_changes(row: &mut V, original: &Value, changed: &Value) -> Result<(), String> {
    for (key, next) in changed.as_object().ok_or("invalid session edit")? {
        if original.get(key) != Some(next) {
            quota_guard::set(row, key, js::from_serde(next));
        }
    }
    if let V::Object(fields) = row {
        fields.retain(|(key, _)| {
            let name = key.to_string_lossy();
            !key.is_well_formed()
                || changed.get(name.as_str()).is_some()
                || original.get(name.as_str()).is_none()
        });
    }
    Ok(())
}

/// Use the typed commit outcome to distinguish rejected updates from an
/// uncertain durable replacement. Confirm the latter through the journal
/// before allowing the caller to refresh the runtime or clean up resources.
pub(crate) fn transact_session<T>(
    records: &SessionRecords,
    source: &str,
    id: &str,
    apply: impl FnOnce(&mut RecordTables) -> Result<T, String>,
) -> Result<T, String> {
    transact_sessions(records, source, &[JsString::from(id)], apply)
}

pub(crate) fn transact_sessions<T>(
    records: &SessionRecords,
    source: &str,
    ids: &[JsString],
    apply: impl FnOnce(&mut RecordTables) -> Result<T, String>,
) -> Result<T, String> {
    transact_records(records, source, ids, &[], apply)
}

pub(crate) fn transact_records<T>(
    records: &SessionRecords,
    source: &str,
    session_ids: &[JsString],
    directory_ids: &[JsString],
    apply: impl FnOnce(&mut RecordTables) -> Result<T, String>,
) -> Result<T, String> {
    let projection = |tables: &RecordTables| {
        session_ids
            .iter()
            .map(|id| tables.sessions.get(id))
            .chain(directory_ids.iter().map(|id| tables.directories.get(id)))
            .map(|row| row.map(js::json_stringify_or_undefined))
            .collect::<Vec<_>>()
    };
    let mut candidate = None;
    let outcome = records.transact(source, |tables| {
        let previous = projection(tables);
        let result = apply(tables)?;
        candidate = Some((previous, projection(tables), result));
        Ok(())
    });
    match outcome {
        Ok(()) => candidate
            .map(|(_, _, result)| result)
            .ok_or_else(|| "missing session commit result".into()),
        Err(
            error @ (MutationError::CommitUncertain(_)
            | MutationError::RefreshRequired(_)
            | MutationError::RecoveryRequired),
        ) => {
            let unresolved = |detail: &str| format!("SESSION_COMMIT_UNCERTAIN: {error}; {detail}");
            records.recover().map_err(|detail| unresolved(&detail))?;
            let recovered = records
                .read(projection)
                .map_err(|detail| unresolved(&detail))?;
            if matches!(&error, MutationError::RecoveryRequired) {
                // This closure never ran. A caller may re-evaluate against
                // the newly loaded state, but must discard its previous plan.
                return Err("SESSION_REVISION_CONFLICT".into());
            }
            let (previous, expected, result) =
                candidate.ok_or_else(|| unresolved("missing proposed records"))?;
            if matches!(&error, MutationError::CommitUncertain(_)) && recovered == expected {
                // A read may include staged rows. An edit-free mutation
                // verifies durability before returning the committed result.
                let durable = records
                    .mutate(source, |tables| Ok(projection(tables)))
                    .map_err(|detail| unresolved(&detail))?;
                if durable == expected {
                    return Ok(result);
                }
                return Err(unresolved("records changed during confirmation"));
            }
            if recovered == previous {
                Err("SESSION_REVISION_CONFLICT".into())
            } else {
                Err(unresolved(
                    "recovered records differ from the original state",
                ))
            }
        }
        Err(error) => Err(error.to_string()),
    }
}

fn publish_profile_change(host: &Host, id: &str, before: &Value, current: &Value) {
    let task_binding_changed = before["taskBoundTaskId"] != current["taskBoundTaskId"];
    let chat_scope_changed = CHAT_SCOPE_FIELDS
        .iter()
        .any(|key| before[*key] != current[*key]);
    if chat_scope_changed
        || before["label"] != current["label"]
        || before["workspaceState"] != current["workspaceState"]
        || before["worktreePath"] != current["worktreePath"]
        || before["autoCommit"] != current["autoCommit"]
        || before["autoSync"] != current["autoSync"]
        || before["autoContinue"] != current["autoContinue"]
    {
        host.publish(id, value(json!({"type":"session_updated","sessionId":id,
            "label":current["label"],"dirId":current["dirId"],"workspaceState":current["workspaceState"],
            "worktreePath":current["worktreePath"],"autoCommit":current["autoCommit"],
            "autoSync":current["autoSync"],
            "autoContinue":current["autoContinue"],"taskBindingChanged":task_binding_changed,
            "chatScopeChanged":chat_scope_changed,
            "taskBoundTaskId":current["taskBoundTaskId"]})), false);
    }
    let cli_accounts_changed = before["cliAccounts"] != current["cliAccounts"];
    if !current["pendingConfiguration"].is_null()
        && (before["pendingConfiguration"] != current["pendingConfiguration"]
            || cli_accounts_changed)
    {
        host.publish(
            id,
            value(
                json!({"type":"session_configuration_pending","sessionId":id,
            "pendingConfiguration":current["pendingConfiguration"]}),
            ),
            false,
        );
    } else if before["pendingConfiguration"] != current["pendingConfiguration"]
        || cli_accounts_changed
        || multicc_core::session_pending_configuration::CONFIG_FIELDS
            .iter()
            .any(|key| before[*key] != current[*key])
    {
        host.publish(
            id,
            value(json!({"type":"session_configuration_applied","sessionId":id})),
            false,
        );
    }
    if before["taskState"]["apiError"] != current["taskState"]["apiError"]
        && current["taskState"]["apiError"].is_null()
    {
        let record_js = js::from_serde(current);
        host.publish(
            id,
            super::frames::task_state_payload_from_record(&record_js),
            false,
        );
    }
    if chat_scope_changed {
        let reason = if task_binding_changed {
            "task_binding_changed"
        } else {
            "chat_scope_changed"
        };
        host.hub.disconnect(id, 1000, reason);
    }
}

pub(crate) fn publish(app: &App, id: &str, event: Value) {
    app.native_chat.publish(id, value(event), false);
}

/// Invoke while holding the live session lock, before taking the record for a
/// new turn. A persisted pending edit survives a daemon crash.
pub(super) async fn apply_pending(app: &App, id: &str, state: &mut Session) -> Result<(), String> {
    refresh_chat(app, id, state).await?;
    if !js::truthy_opt(state.stored.record.get("pendingConfiguration")) {
        return Ok(());
    }
    let old_route = state.stored.record.clone();
    super::turn_runtime::assert_idle(app, id, &old_route).await?;
    let root = app.data_root.clone();
    let home = app.home_dir.clone();
    let records = app.session_records()?;
    let id = id.to_owned();
    let _records = app.native_chat.records.lock().await;
    let updated = shell::blocking(move || {
        transact_session(
            &records,
            "session.apply-pending-configuration",
            &id,
            |tables| {
                let row = editable(tables, &id)?;
                let pending = row.get("pendingConfiguration").cloned().unwrap_or(V::Null);
                if store::text(&pending, "source") == super::cli_handoff::SOURCE {
                    let target =
                        store::optional_text(&pending, "cli").ok_or("missing staged CLI")?;
                    let fresh = pending.get("fresh") == Some(&V::Bool(true));
                    let before = js::to_serde(row);
                    let mut after = before.clone();
                    super::cli_handoff::apply(&root, &home, &id, &mut after, &target, fresh)?;
                    merge_changes(row, &before, &after)?;
                    return Ok(row.clone());
                }
                let Some(configuration) = pending.get("profile") else {
                    return Err("invalid pending configuration".into());
                };
                let old_provider = store::optional_text(row, "provider");
                let old_native_id = store::optional_text(row, "cliSessionId");
                for key in multicc_core::session_pending_configuration::CONFIG_FIELDS {
                    if let Some(setting) = configuration.get(key) {
                        quota_guard::set(row, key, setting.clone());
                    }
                }
                let fresh = pending.get("fresh") == Some(&V::Bool(true));
                if fresh {
                    let native_id = if store::is_claude(row) {
                        V::from(
                            multicc_core::random_id::random_uuid_v4()
                                .map_err(|error| error.to_string())?,
                        )
                    } else {
                        V::Null
                    };
                    quota_guard::set(row, "cliSessionId", native_id);
                    quota_guard::set(row, "_streamSessionId", V::Null);
                } else if store::is_codex(row) {
                    let new_provider = store::optional_text(row, "provider");
                    if old_provider != new_provider {
                        if let Some(native_id) = old_native_id {
                            let prepared = multicc_core::cli_switch_route::prepare(
                                &multicc_core::cli_switch_route::Input {
                                    cli: "codex".into(),
                                    logical_session_id: id.clone(),
                                    home_dir: home.clone(),
                                    native_session_id: Some(native_id),
                                    from_provider_id: old_provider,
                                    to_provider_id: new_provider,
                                    fresh: false,
                                },
                            )?;
                            if prepared.native_session_exists == Some(false) {
                                quota_guard::set(row, "cliSessionId", V::Null);
                                quota_guard::set(row, "_streamSessionId", V::Null);
                            }
                        }
                    }
                }
                if let Some(V::Object(_)) = row.get("taskState") {
                    let mut task_state = row.get("taskState").cloned().unwrap_or(V::Null);
                    quota_guard::set(&mut task_state, "apiError", V::Null);
                    if store::text(&task_state, "runState") == "error" {
                        quota_guard::set(&mut task_state, "runState", V::from("idle"));
                    }
                    if store::text(&task_state, "classifyState") == "E" {
                        quota_guard::set(&mut task_state, "classifyState", V::Null);
                    }
                    quota_guard::set(row, "taskState", task_state);
                }
                quota_guard::set(row, "pendingConfiguration", V::Null);
                Ok(row.clone())
            },
        )
    })
    .await?;
    refresh_live(state, updated, None).await;
    if state.stored.record != old_route {
        let id = store::text(&state.stored.record, "id");
        if old_route.get("pendingCliHandoff") != state.stored.record.get("pendingCliHandoff") {
            let fresh = old_route
                .get("pendingConfiguration")
                .and_then(|pending| pending.get("fresh"))
                == Some(&V::Bool(true));
            publish(
                app,
                &id,
                super::cli_handoff::switch_event(&js::to_serde(&state.stored.record), fresh)?,
            );
        }
        publish(
            app,
            &id,
            json!({"type":"session_configuration_applied","sessionId":id}),
        );
        let had_error_state = old_route.get("taskState").is_some_and(|t| {
            js::truthy_opt(t.get("apiError")) || store::text(t, "classifyState") == "E"
        });
        let has_error_state = state.stored.record.get("taskState").is_some_and(|t| {
            js::truthy_opt(t.get("apiError")) || store::text(t, "classifyState") == "E"
        });
        if had_error_state && !has_error_state {
            app.native_chat
                .publish(&id, super::frames::task_state_payload(&state.stored), false);
        }
    }
    Ok(())
}

/// A removed session remains recognizable to an already-attached socket until
/// that socket exits. Removing the map entry lets future opens restore anew.
pub(super) fn removed(state: &Session) -> bool {
    state.stored.record == V::Null
}

/// Compare the admitted scope while holding the same live lock used for a
/// turn claim. HTTP task/dir mutations refresh the record under that lock.
pub(super) fn admitted_scope_is_current(state: &Session, admitted: &V) -> bool {
    available(state)
        && CHAT_SCOPE_FIELDS.iter().all(|key| {
            state.stored.record.get(key).unwrap_or(&V::Null)
                == admitted.get(key).unwrap_or(&V::Null)
        })
}

/// Recheck the admitted scope before attaching to the hub or emitting history.
pub(super) async fn refresh_admitted_chat(
    app: &App,
    id: &str,
    state: &mut Session,
    admitted: &V,
) -> Result<(), String> {
    refresh_chat(app, id, state).await?;
    if !admitted_scope_is_current(state, admitted) {
        return Err("chat session scope changed; reconnect required".into());
    }
    Ok(())
}

pub(super) async fn refresh_chat(app: &App, id: &str, state: &mut Session) -> Result<(), String> {
    check_pause(Some(state), None)?;
    let _records = app.native_chat.records.lock().await;
    let records = app.session_records()?;
    let (root, home, package, session_id) = (
        app.data_root.clone(),
        app.home_dir.clone(),
        app.package_root.clone(),
        id.to_owned(),
    );
    let previous = state.stored.record.clone();
    let next = shell::blocking(move || {
        let id = session_id;
        let key = JsString::from(id.as_str());
        let Some(mut row) = records.read(|tables| tables.sessions.get(&key).cloned())? else {
            return Ok(None);
        };
        if ensure_chat(&row).is_err() {
            return Ok(None);
        }
        if store::is_claude(&row) && thread(&row).is_empty() {
            let uuid =
                multicc_core::random_id::random_uuid_v4().map_err(|error| error.to_string())?;
            row = transact_session(&records, "chat.ensure-native-id", &id, |tables| {
                let saved = editable(tables, &id)?;
                ensure_chat(saved)?;
                if store::is_claude(saved) && thread(saved).is_empty() {
                    quota_guard::set(saved, "cliSessionId", V::from(uuid));
                }
                Ok(saved.clone())
            })?;
        }
        let cwd_changes = [
            "cwd",
            "worktreePath",
            "workspaceState",
            "dirId",
            "type",
            "loginFlow",
        ]
        .iter()
        .any(|key| row.get(key) != previous.get(key));
        let cwd = if cwd_changes {
            Some(store::resolve_cwd(&row, &root, &home, &package, &id)?)
        } else {
            None
        };
        Ok(Some((row, cwd)))
    })
    .await?;
    let Some((record, cwd)) = next else {
        retire_deleted_session(&app.native_chat, id, Some(state)).await;
        return Err("session not found".into());
    };
    refresh_live(state, record, cwd).await;
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PausePolicy {
    CancelActive,
    Idle,
    Disconnected,
    Restore,
}

pub(crate) async fn pause_and_wait(
    app: &App,
    id: &str,
    policy: PausePolicy,
) -> Result<(PausedSession, Value), String> {
    pause_for_lifecycle(app, id, policy, false).await
}

pub(crate) async fn pause_for_lifecycle(
    app: &App,
    id: &str,
    policy: PausePolicy,
    directory_cascade: bool,
) -> Result<(PausedSession, Value), String> {
    let lifecycle = app.native_chat.lock_lifecycle(id).await;
    let record = read_record(app, id).await?;
    let internal = record.get("taskExecutionSlot") == Some(&Value::Bool(true));
    if record.is_null() || (internal && !directory_cascade) {
        return Err("session not found".into());
    }
    let queue = app.data_root.join("orchestration.sqlite");
    let session = id.to_owned();
    let queued = shell::blocking(move || {
        let snapshot = multicc_core::orchestration_store::chat_queue_snapshot(&queue, &session)?;
        Ok(match snapshot.get("items") {
            Some(V::Array(items)) => items.len(),
            _ => 0,
        })
    })
    .await?;
    if policy == PausePolicy::Idle && queued > 0 {
        return Err("session is still active".into());
    }
    let state = if record["type"] != "aux" && store::public_chat(&js::from_serde(&record)) {
        Some(load_chat(app, id).await?)
    } else {
        loaded(&app.native_chat, id).await
    };
    let Some(state) = state else {
        super::turn_runtime::assert_idle(app, id, &js::from_serde(&record)).await?;
        return Ok((
            PausedSession(Arc::new(PauseGuard {
                id: id.to_owned(),
                busy: None,
                _lifecycle: lifecycle,
            })),
            json!({"alive":false,"busy":false,"queued":queued,"pid":null,"isStreaming":false}),
        ));
    };
    let (pause, before) = {
        let mut state = state.lock().await;
        check_pause(Some(&state), None)?;
        if state.active.is_none() && !state.shell_worker {
            super::turn_runtime::assert_idle(app, id, &state.stored.record).await?;
        }
        let active = state.active.is_some() || state.shell_worker;
        let connected =
            policy == PausePolicy::Disconnected && app.native_chat.hub.client_count(id) > 0;
        if (policy != PausePolicy::CancelActive && active) || connected {
            return Err("session is still active".into());
        }
        state.lifecycle_busy.store(true, Ordering::Release);
        let pause = PausedSession(Arc::new(PauseGuard {
            id: id.to_owned(),
            busy: Some(state.lifecycle_busy.clone()),
            _lifecycle: lifecycle,
        }));
        let busy = state.active.is_some();
        let pid = state
            .resident_claude
            .as_ref()
            .filter(|resident| resident.lane.alive())
            .map(|resident| resident.lane.pid());
        if let Some(cancel) = state.active.as_mut().and_then(super::Active::take_cancel) {
            let _ = cancel.send(());
        }
        let before = json!({"alive":busy || pid.is_some(),"busy":busy,"queued":queued,"pid":pid,"isStreaming":busy});
        (pause, before)
    };
    let stop = async {
        loop {
            let state = state.lock().await;
            if state.active.is_none() && !state.shell_worker {
                return;
            }
            drop(state);
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), stop)
        .await
        .map_err(|_| "session is still active")?;
    let record = {
        let mut state = state.lock().await;
        super::retire_claude_resident(app, id, &mut state).await?;
        state.stored.record.clone()
    };
    super::turn_runtime::assert_idle(app, id, &record).await?;
    Ok((pause, before))
}

pub(crate) async fn remove<P, R, F>(
    app: &App,
    id: &str,
    pause: &PausedSession,
    directory: Option<JsString>,
    prepare: impl FnOnce(&Value, &mut RecordTables) -> Result<P, String> + Send + 'static,
    cleanup: impl FnOnce(P, Arc<SessionRecords>) -> F + Send + 'static,
) -> Result<R, String>
where
    P: Send + 'static,
    R: Send + 'static,
    F: std::future::Future<Output = Result<R, String>> + Send + 'static,
{
    check_id(id)?;
    let records = app.session_records()?;
    let host = app.native_chat.clone();
    let id = id.to_owned();
    let pause = pause.clone();
    tokio::spawn(async move {
        pause.check_id(&id)?;
        let mut locked = lock_session(&host, &id).await;
        check_pause(locked.live.as_deref(), Some(&pause))?;
        if locked
            .live
            .as_ref()
            .is_some_and(|s| s.active.is_some() || s.shell_worker)
        {
            return Err("session is still active".into());
        }
        let session = id.clone();
        let commit_owner = records.clone();
        let result = shell::blocking(move || {
            let key = JsString::from(session.as_str());
            transact_records(
                &commit_owner,
                "http.delete-session",
                std::slice::from_ref(&key),
                directory.as_slice(),
                |tables| {
                    let record = tables
                        .sessions
                        .get(&key)
                        .map(js::to_serde)
                        .ok_or("session not found")?;
                    let result = prepare(&record, tables)?;
                    tables.sessions.remove(&key);
                    Ok(result)
                },
            )
        })
        .await?;
        retire_deleted_session(&host, &id, locked.live.as_deref_mut()).await;
        // ID allocation and lazy loading use the same records mutex. Hold it
        // through cleanup so an ID reused by another request keeps its files.
        drop(locked.live.take());
        cleanup(result, records).await
    })
    .await
    .map_err(|e| e.to_string())?
}

pub(crate) async fn restart_chat(app: &App, id: &str) -> Result<Value, String> {
    let record = read_record(app, id).await?;
    if record.is_null() {
        return Err("Session not found".into());
    }
    if record["kind"] != "chat" {
        return Err(
            "restart-spawn only applies to chat sessions; terminal sessions use /restart".into(),
        );
    }
    let (pause, before) = pause_and_wait(app, id, PausePolicy::CancelActive).await?;
    let cancelled = before["busy"] == true;
    let mut archived = Value::Null;
    if matches!(record["cli"].as_str(), Some("codex" | "codex-exp")) {
        use multicc_core::native_session_guard::{CodexOptions, CodexRolloutGuard};

        let home = app.home_dir.clone();
        let managed = record["provider"]
            .as_str()
            .is_some_and(|provider| !matches!(provider, "" | "_default_" | "codex-official"));
        let codex_home = if managed
            && record["cliSessionId"]
                .as_str()
                .is_some_and(super::codex::valid_thread)
        {
            Some(super::codex::managed_home(&home, id).await?)
        } else if !managed {
            Some(
                std::env::var_os("CODEX_HOME")
                    .filter(|p| !p.is_empty())
                    .map(std::path::PathBuf::from)
                    .unwrap_or_else(|| home.join(".codex")),
            )
        } else {
            None
        };
        if let Some(codex_home) = codex_home {
            let original_provider = record["provider"].clone();
            let (_, result) = change_record_with(
                app,
                id,
                Some(pause.clone()),
                false,
                false,
                move |record, busy| {
                    if busy || record["provider"] != original_provider {
                        return Err("session is still active".into());
                    }
                    let options = CodexOptions::from_js(&js::from_serde(&json!({"homeDir":home})));
                    if !record["cliSessionId"]
                        .as_str()
                        .is_some_and(super::codex::valid_thread)
                    {
                        return Ok(Value::Null);
                    }
                    let result = CodexRolloutGuard::new(options).enforce(
                        &js::from_serde(record),
                        true,
                        &js::from_serde(&json!({"codexHome":codex_home})),
                        now_ms() as f64,
                    );
                    let result = js::to_serde(&result.value);
                    match result["action"].as_str() {
                        Some("archived") => {
                            record["cliSessionId"] = Value::Null;
                            record
                                .as_object_mut()
                                .ok_or("invalid session record")?
                                .remove("_streamSessionId");
                            Ok(result["archived"].clone())
                        }
                        Some("blocked" | "error") => Err("Codex rollout archive failed".into()),
                        _ => Ok(Value::Null),
                    }
                },
            )
            .await?;
            archived = result;
        }
    }
    app.native_chat.hub.clear_replay(id);
    publish(
        app,
        id,
        json!({"type":"session_spawn_restarted","sessionId":id,"cli":record["cli"]}),
    );
    Ok(json!({"ok":true,"before":before,"cancelled":if cancelled {
        json!({"ok":true})
    } else { Value::Null },"rolloutArchived":archived,"cli":record["cli"]}))
}

pub(crate) fn stamp_task_state(state: &mut Value, action: &str, request: &Value) {
    match action {
        "dispatch-state" => {
            state["classifyState"] = json!("D");
            state["classifyUpdatedAt"] = json!(now_ms());
            state["phase"] = json!("idle");
            state["endedAt"] = json!(now_ms());
            if request["goal"].is_string() {
                state["goal"] = request["goal"].clone();
            }
        }
        "set-goal-achieved" => {
            state["goalState"] = json!("achieved");
            state["goalStateManualAt"] = json!(now_ms());
        }
        _ => unreachable!("unsupported task-state action"),
    }
}

pub(crate) async fn runtime_facts(app: &App, record: &Value) -> Result<Value, String> {
    let id = record["id"].as_str().ok_or("invalid session record")?;
    let live = live(app, id).await;
    let row = js::from_serde(record);
    let (root, home, package, session, stored) = (
        app.data_root.clone(),
        app.home_dir.clone(),
        app.package_root.clone(),
        id.to_owned(),
        row.clone(),
    );
    let cwd =
        shell::blocking(move || store::resolve_cwd(&stored, &root, &home, &package, &session))
            .await?;
    let model = record["model"]
        .as_str()
        .or_else(|| record["reportedModel"].as_str());
    let (effort, availability) = super::launch::init_facts(app, &row, model).await;
    let last = live["lastActivity"]
        .as_u64()
        .and_then(|at| js::json::date_to_iso_string(at as f64));
    let directory = read_directory(app, record["dirId"].as_str().unwrap_or_default()).await?;
    let merge = if directory.is_null() {
        Value::Null
    } else {
        app.session_merge.get(record, &directory)
    };
    let cli = record["cli"].as_str().unwrap_or("claude");
    let mut states = record["cliStates"].as_object().cloned().unwrap_or_default();
    if record["kind"] == "chat" && !states.contains_key(cli) {
        states.insert(
            cli.into(),
            multicc_core::cli_switch::active_state(
                record,
                &json!(now_ms()),
                multicc_core::cli_capability::is_providerless(cli),
                &[],
            )?,
        );
    }
    let providerless: Vec<_> = multicc_core::cli_switch::SUPPORTED_CHAT_CLIS
        .into_iter()
        .filter(|cli| multicc_core::cli_capability::is_providerless(cli))
        .collect();
    let cli_states = multicc_core::cli_switch::state_summary(&json!({
        "cliStates":states,"providerlessClis":providerless,
    }))?;
    let selection = multicc_core::auto_provider_config::provider_selection_dto(
        &json!({"input":record["providerSelection"],"facts":multicc_core::provider_misc::routing_facts()}).to_string(),
    ).and_then(|raw| serde_json::from_str::<Value>(&raw).map_err(|e| e.to_string()))?;
    let provider_base_url = if selection["mode"] == "auto" {
        None
    } else {
        let preferred = if cli == "codex" || cli == "codex-exp" {
            "codex"
        } else {
            "claude"
        };
        let provider_id = record["provider"]
            .as_str()
            .map(str::trim)
            .filter(|id| !id.is_empty() && *id != "_default_")
            .map(ToOwned::to_owned);
        match provider_id {
            Some(pid) => {
                let (root, home) = (app.data_root.clone(), app.home_dir.clone());
                shell::blocking(move || {
                    Ok(
                        multicc_core::provider_catalog_snapshot::resolve_provider_base_url(
                            &root, &home, preferred, &pid,
                        ),
                    )
                })
                .await
                .ok()
                .flatten()
            }
            None => None,
        }
    };
    let active = live["exists"].clone();
    let clients = live["clients"].clone();
    Ok(json!({
        "runtime":{
            "sessionCwd":cwd,"effectiveModel":model,"effectiveEffort":effort,
            "chatActive":active,"chatClients":clients,"chatLastActivity":last,"chatStreaming":live["streaming"],
            "active":active,"clients":clients,"lastActivity":last,"mergeState":merge,
            "subagent":multicc_core::session_admin::subagent_dto(record.get("subagent")),
        },
        "providerBaseUrl":provider_base_url,
        "providerSelection":selection,"cliStates":cli_states,"cliAvailability":availability,
        "pendingCliHandoff":multicc_core::cli_switch_runtime::plan("handoffSummary",&json!({"handoff":record["pendingCliHandoff"]}))?,
    }))
}

pub(crate) async fn shell_read(app: &App, request: Value) -> Result<Value, String> {
    let root = app.data_root.clone();
    let home = app.home_dir.clone();
    let package = app.package_root.clone();
    let owner = app.session_records()?;
    shell::blocking(move || {
        let operation = request["op"].as_str().unwrap_or_default();
        if operation == "artifacts" {
            let db_file = root.join("task-shells.sqlite");
            return multicc_core::task_store::TaskStore::with_pooled_reader(&db_file, |tasks| {
                task_artifacts(&root, &home, tasks, &request)
            })?
            .ok_or_else(|| "task_not_found".to_owned());
        }
        if operation == "shell-artifacts-scope" {
            let shell_id = request["shellId"].as_str().ok_or("missing shell id")?;
            let db_file = root.join("task-shells.sqlite");
            let current =
                multicc_core::task_store::TaskStore::with_pooled_reader(&db_file, |tasks| {
                    let shell = tasks.delivery_record("shell", shell_id)?;
                    if shell.is_null() {
                        return Err("shell_not_found".into());
                    }
                    Ok(shell["currentTaskId"]
                        .as_str()
                        .filter(|id| !id.is_empty())
                        .map(str::to_owned))
                })?
                .ok_or_else(|| "shell_not_found".to_owned())?;
            return Ok(json!({"taskId": current}));
        }
        if operation == "task-entry" {
            let db_file = root.join("task-shells.sqlite");
            return multicc_core::task_store::TaskStore::with_pooled_reader(&db_file, |tasks| {
                task_entry(&root, &home, &package, &owner, tasks, &request)
            })?
            .ok_or_else(|| "task_not_found".to_owned());
        }
        let mut tasks = shell::task_store(&root)?;
        let shell_id = request["shellId"].as_str().ok_or("missing shell id")?;
        let shell = tasks.shell_record(shell_id)?;
        if matches!(
            operation,
            "relations-list" | "relations-create" | "relations-remove"
        ) {
            let action = match operation {
                "relations-list" => "relationList",
                "relations-create" => "relationCreate",
                _ => "relationRemove",
            };
            let answer = tasks.run(
                &json!({
                    "op":"rule","action":action,"shellId":shell_id,"input":request,"now":now_ms(),
                })
                .to_string(),
            )?;
            return serde_json::from_str(&answer).map_err(|e| e.to_string());
        }
        let source = shell["sourceSessionId"]
            .as_str()
            .ok_or("invalid shell source")?;
        let current = shell["currentTaskId"].as_str().filter(|id| !id.is_empty());
        multicc_core::task_store::TaskStore::with_chat_scope(
            &root.join("task-shells.sqlite"),
            shell_id,
            source,
            |id, directory| {
                owner
                    .read(|tables| {
                        tables
                            .sessions
                            .get(&JsString::from(id))
                            .is_some_and(|record| {
                                record.get("taskExecutionSlot") != Some(&V::Bool(true))
                                    && record.get("dirId").map(js::to_serde).as_ref() == directory
                            })
                    })
                    .unwrap_or(false)
            },
            |tasks, sessions| {
                let task = match current {
                    Some(id) => tasks.delivery_record("task", id)?,
                    None => Value::Null,
                };
                let target = if task["ready"] == true {
                    task["sessionId"].as_str().ok_or("invalid task execution")?
                } else {
                    source
                };
                match operation {
                    "chat" => Ok(json!({"shellId":shell_id,"sourceSessionId":source,
                        "taskId":current,"executionSessionId":target,"activeSessionId":target,
                        "sessionIds":sessions,"taskShortCode":task_short_code(&root, current)?})),
                    "shell-artifacts-scope" => Ok(json!({"taskId":current})),
                    "shell-history" => shell_history(&root, tasks, sessions, target, &request),
                    "task-index" => shell_task_index(&root, &shell, sessions, &request),
                    "detail" => task_detail(&root, tasks, &shell, source, &request),
                    _ => Err("invalid shell read".into()),
                }
            },
        )
    })
    .await
}

struct ShortCodeCache {
    path: PathBuf,
    stamp: Option<(std::time::SystemTime, u64)>,
    by_task_id: std::collections::HashMap<String, String>,
}

pub(crate) fn task_short_code(root: &Path, task: Option<&str>) -> Result<String, String> {
    let Some(task) = task else {
        return Ok(String::new());
    };
    static CACHE: std::sync::OnceLock<std::sync::Mutex<Option<ShortCodeCache>>> =
        std::sync::OnceLock::new();
    let file = root.join("task-short-codes.json");
    let stamp = std::fs::metadata(&file)
        .ok()
        .and_then(|meta| Some((meta.modified().ok()?, meta.len())));
    let lock = CACHE.get_or_init(|| std::sync::Mutex::new(None));
    if let Ok(guard) = lock.lock() {
        if let Some(cached) = guard.as_ref() {
            if cached.path == file && cached.stamp == stamp {
                return Ok(cached.by_task_id.get(task).cloned().unwrap_or_default());
            }
        }
    }
    let mut by_task_id = std::collections::HashMap::new();
    if let Ok(bytes) = std::fs::read(&file) {
        if let Ok(doc) = multicc_core::json_lenient::from_slice::<Value>(&bytes) {
            let map = doc
                .get("data")
                .and_then(|d| d.get("byTaskId"))
                .or_else(|| doc.get("byTaskId"))
                .and_then(Value::as_object);
            if let Some(map) = map {
                by_task_id.reserve(map.len());
                for (id, value) in map {
                    if let Some(code) = value.as_str() {
                        let code = code.trim().to_ascii_uppercase();
                        if code.len() == 4 && code.bytes().all(|b| b.is_ascii_alphanumeric()) {
                            by_task_id.insert(id.clone(), code);
                        }
                    }
                }
            }
        }
    }
    let found = by_task_id.get(task).cloned().unwrap_or_default();
    if let Ok(mut guard) = lock.lock() {
        *guard = Some(ShortCodeCache {
            path: file,
            stamp,
            by_task_id,
        });
    }
    Ok(found)
}

fn attach_history_turn_progress_json(item: &mut Value) {
    if item["role"] != "assistant" || item.get("turnProgress").is_some_and(|v| !v.is_null()) {
        return;
    }
    let Some(tools) = item.get("tools").and_then(Value::as_array) else {
        return;
    };
    if tools.is_empty() {
        return;
    }
    let content = item["content"].as_str().unwrap_or("");
    let turn_id = item["turnId"].as_str().unwrap_or("");
    if let Some(progress) =
        multicc_core::turn_progress::live_trace::turn_progress_from_history_tools(
            tools, content, turn_id,
        )
    {
        item["turnProgress"] = progress;
    }
}

fn shell_history(
    root: &Path,
    tasks: &multicc_core::task_store::TaskStore,
    sessions: Vec<String>,
    target: &str,
    request: &Value,
) -> Result<Value, String> {
    let history_root = root.join("chat_history");
    let include_hidden = request["includeHidden"] == true;
    let mut messages = Vec::new();
    for id in sessions {
        check_id(&id)?;
        let hidden = if include_hidden {
            Default::default()
        } else {
            chat_history_file::read_hidden_ids(&chat_history_file::visibility_path(
                &history_root,
                &id,
            ))
            .map_err(|e| e.to_string())?
        };
        let transcript =
            store::read_messages(&chat_history_file::transcript_path(&history_root, &id), &id)?;
        for mut row in transcript {
            let Some(V::String(message_id)) = row.get("id") else {
                continue;
            };
            if hidden.contains(message_id) {
                continue;
            }
            let message_id = message_id.clone();
            let mut joined = JsString::from_rust_str(&format!("{id}:"));
            joined.push(&message_id);
            let streaming = id == target && row.get("streaming") == Some(&V::Bool(true));
            quota_guard::set(&mut row, "id", V::String(joined));
            quota_guard::set(&mut row, "sourceSessionId", V::from(id.clone()));
            quota_guard::set(&mut row, "sourceMessageId", V::String(message_id));
            quota_guard::set(&mut row, "streaming", V::Bool(streaming));
            messages.push(row);
        }
    }
    messages.sort_by(store::shell_message_order);
    let around = request["around"].as_str().filter(|id| !id.is_empty());
    let before = request["before"].as_str().filter(|id| !id.is_empty());
    let limit = request
        .get("limit")
        .map(js::serde::js_string)
        .and_then(|limit| multicc_core::session_git::parse_int10(&limit))
        .filter(|limit| *limit != 0)
        .unwrap_or(5)
        .clamp(1, 100) as usize;
    let end = if let Some(cursor) = around.or(before) {
        let found = messages.iter().position(|row| {
            ["id", "sourceMessageId"]
                .iter()
                .any(|field| row.get(field) == Some(&V::from(cursor)))
        });
        let Some(found) = found else {
            return Ok(json!({"messages":[],"hasMore":false,"found":false}));
        };
        if around.is_some() {
            (found + limit.div_ceil(2)).min(messages.len())
        } else {
            found
        }
    } else {
        messages.len()
    };
    let start = end.saturating_sub(limit);
    let mut rows = Vec::new();
    for mut row in messages.drain(start..end) {
        store::apply_shell_attribution(tasks, &mut row)?;
        let mut item = js::to_serde(&row);
        attach_history_turn_progress_json(&mut item);
        rows.push(item);
    }
    let mut output = json!({"messages":rows,"hasMore":start > 0});
    if around.is_some() {
        output["found"] = json!(true);
        output["hasNewer"] = json!(!messages[start..].is_empty());
    }
    Ok(output)
}

fn shell_task_index(
    root: &Path,
    shell: &Value,
    sessions: Vec<String>,
    request: &Value,
) -> Result<Value, String> {
    let mut tasks = shell::task_store(root)?;
    let shell_id = shell["id"].as_str().unwrap_or_default();
    let target = shell["currentTaskId"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or_else(|| shell["defaultTaskId"].as_str().filter(|s| !s.is_empty()));
    let include_empty = request["includeEmpty"] == true;
    let session_set: std::collections::HashSet<&str> =
        sessions.iter().map(String::as_str).collect();
    let history_root = root.join("chat_history");
    let summaries = multicc_core::chat_history_index_db::TranscriptSummaries::new(&history_root);
    let mut counts = std::collections::HashMap::new();
    for sid in &sessions {
        if check_id(sid).is_err() {
            continue;
        }
        if let Ok(summary) = summaries.count_and_last_timestamp(sid) {
            counts.insert(sid.as_str(), summary);
        }
    }
    let raw_tasks = tasks
        .run(&json!({ "op": "list", "kind": "task" }).to_string())
        .unwrap_or_else(|_| "[]".into());
    let all_tasks: Vec<Value> = serde_json::from_str(&raw_tasks).unwrap_or_default();
    let mut entries = Vec::new();
    for task in all_tasks {
        let Some(tid) = task["id"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        let sid = task["sessionId"].as_str().unwrap_or_default();
        let owned = task["ownerShellId"].as_str() == Some(shell_id)
            || (!sid.is_empty() && session_set.contains(sid));
        if !owned {
            continue;
        }
        let (message_count, last_at) = counts.get(sid).copied().unwrap_or_default();
        let is_target = target == Some(tid);
        if !include_empty && message_count == 0 && !is_target {
            continue;
        }
        let ready = task["ready"].as_bool().unwrap_or(true);
        let short_code = task_short_code(root, Some(tid)).unwrap_or_default();
        entries.push(json!({
            "taskId": tid,
            "title": task["title"],
            "status": task["status"],
            "sessionId": sid,
            "shortCode": short_code,
            "isTarget": is_target,
            "messageCount": message_count,
            "lastMessageAt": last_at,
            "capabilities": {
                "canDetach": ready,
                "canSelectTarget": ready,
            },
        }));
    }
    Ok(json!({
        "shellId": shell_id,
        "cursorVersion": shell["cursorVersion"].as_i64().unwrap_or(0),
        "targetTaskId": target,
        "tasks": entries,
    }))
}

fn task_detail(
    root: &Path,
    tasks: &multicc_core::task_store::TaskStore,
    shell: &Value,
    source: &str,
    request: &Value,
) -> Result<Value, String> {
    let shell_id = shell["id"].as_str().unwrap_or_default();
    let task_id = request["taskId"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or("task_not_found")?;
    let task = tasks.delivery_record("task", task_id)?;
    if task.is_null() {
        return Err("task_not_found".into());
    }
    let linked = task["ownerShellId"] == shell_id
        || shell["currentTaskId"] == task_id
        || !tasks
            .delivery_record("link", &format!("{shell_id}:{task_id}"))?
            .is_null();
    if !linked {
        return Err(crate::app::task_shell::task_rule(
            "task_not_linked",
            404,
            "task is not linked to shell",
            None,
        ));
    }
    let exec_session = task["sessionId"]
        .as_str()
        .filter(|id| !id.is_empty())
        .unwrap_or(source);
    check_id(exec_session)?;
    let history_root = root.join("chat_history");
    let hidden = chat_history_file::read_hidden_ids(&chat_history_file::visibility_path(
        &history_root,
        exec_session,
    ))
    .map_err(|e| e.to_string())?;
    let transcript = store::read_messages(
        &chat_history_file::transcript_path(&history_root, exec_session),
        exec_session,
    )?;
    let mut rows = Vec::new();
    for mut row in transcript {
        if let Some(V::String(message_id)) = row.get("id") {
            if hidden.contains(message_id) {
                continue;
            }
        }
        store::apply_shell_attribution(tasks, &mut row)?;
        let mut item = js::to_serde(&row);
        let row_task = item["taskId"].as_str().unwrap_or_default();
        if !row_task.is_empty() && row_task != task_id {
            continue;
        }
        attach_history_turn_progress_json(&mut item);
        rows.push(item);
    }
    Ok(json!({
        "task": task,
        "execution": {
            "sessionId": exec_session,
            "ready": task["ready"] == true,
        },
        "messages": rows,
    }))
}

fn task_entry(
    root: &Path,
    home: &Path,
    package: &Path,
    owner: &SessionRecords,
    tasks: &multicc_core::task_store::TaskStore,
    request: &Value,
) -> Result<Value, String> {
    let task_id = request["taskId"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or("task_not_found")?;
    let mut task = tasks.delivery_record("task", task_id)?;
    let (board_task, deleted) = multicc_core::task_domain::repository::read_board_task(
        &root.join("task_board.json"),
        task_id,
    )?;
    if task.is_null() && board_task.is_null() {
        return Err("task_not_found".into());
    }
    if task.is_null() {
        let sid = board_task["chatSessionId"].as_str().unwrap_or_default();
        task = json!({
            "id": task_id,
            "dirId": board_task["dirId"],
            "title": board_task["title"],
            "sessionId": if sid.is_empty() { Value::Null } else { json!(sid) },
            "ownerShellId": Value::Null,
            "ready": !sid.is_empty(),
        });
    }
    let session_id = task["sessionId"]
        .as_str()
        .filter(|id| !id.is_empty())
        .or_else(|| {
            board_task["chatSessionId"]
                .as_str()
                .filter(|id| !id.is_empty())
        });
    let owner_shell_id = task["ownerShellId"].as_str().filter(|id| !id.is_empty());
    let owner_shell = match owner_shell_id {
        Some(id) => tasks.delivery_record("shell", id)?,
        None => Value::Null,
    };
    let read_only = deleted
        || board_task["status"] == "archived"
        || js::serde::truthy(&board_task["deleting"])
        || if !owner_shell.is_null() {
            !js::serde::truthy(&owner_shell["standalone"]) && !js::serde::truthy(&task["taskFirst"])
        } else {
            board_task["origin"] != "board"
        };
    let mut rows = Vec::new();
    if let Some(sid) = session_id {
        if check_id(sid).is_ok() {
            let transcript = store::read_messages(
                &chat_history_file::transcript_path(&root.join("chat_history"), sid),
                sid,
            )?;
            for mut row in transcript {
                store::apply_shell_attribution(tasks, &mut row)?;
                let item = js::to_serde(&row);
                let row_task = item["taskId"].as_str().unwrap_or_default();
                if !row_task.is_empty() && row_task != task_id {
                    continue;
                }
                rows.push(item);
            }
        }
    }
    let latest_ts = task_state_reconcile::latest_success_assistant_ts_from_values(&rows);
    let mut cwd = None;
    let classify = match session_id {
        Some(sid) => {
            let record = owner.session(&JsString::from(sid))?;
            // A read-only history has no system/init frame. Use the same session
            // directory, without redirecting missing worktrees to the main checkout.
            cwd = record
                .as_ref()
                .and_then(|r| store::resolve_cwd(r, root, home, package, sid).ok())
                .filter(|path| path.is_dir());
            let persisted = record.and_then(|record| record.get("taskState").map(js::to_serde));
            let schedule = orchestration_store::session_schedule_truth(
                &root.join("orchestration.sqlite"),
                sid,
            )
            .ok()
            .flatten();
            let mut reconciled = task_state_reconcile::reconcile_task_state(
                persisted.as_ref(),
                schedule.as_ref(),
                None,
                false,
                latest_ts,
            );
            if let Some(obj) = reconciled.as_object_mut() {
                if !obj.contains_key("state") {
                    let state_val = obj.get("classifyState").cloned().unwrap_or(Value::Null);
                    obj.insert("state".into(), state_val);
                }
            }
            reconciled
        }
        None => Value::Null,
    };
    Ok(json!({
        "task": task,
        "sessionId": session_id,
        "ownerShellId": owner_shell_id,
        "readOnly": read_only,
        "execution": {
            "sessionId": session_id,
            "cwd": cwd,
            "ready": task["ready"] == true,
            "classify": classify,
        },
        "messages": rows,
    }))
}

fn artifact_file_exists(root: &Path, home: &Path, artifact_id: &str, rel_path: &str) -> bool {
    if !multicc_core::artifact_reference::is_artifact_id(artifact_id) {
        return false;
    }
    let Some(clean) =
        multicc_core::artifact_reference::normalize_relative_path(&JsString::from(rel_path))
    else {
        return false;
    };
    let clean = clean.to_string_lossy();
    root.join("artifacts")
        .join(artifact_id)
        .join(&clean)
        .is_file()
        || home
            .join(".multicc")
            .join("artifacts")
            .join(artifact_id)
            .join(&clean)
            .is_file()
}

type TranscriptStamp = (u64, u128, u64);

struct CachedTaskArtifactRefs {
    stamp: Option<TranscriptStamp>,
    refs: Vec<(multicc_core::artifact_reference::Reference, Option<i64>)>,
}

fn transcript_stamp(path: &Path) -> Option<TranscriptStamp> {
    let meta = std::fs::metadata(path).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let mtime = meta
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_nanos();
        Some((meta.len(), mtime, meta.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        None
    }
}

fn task_artifact_cache(
) -> &'static std::sync::Mutex<std::collections::HashMap<(String, String), CachedTaskArtifactRefs>>
{
    static CACHE: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<(String, String), CachedTaskArtifactRefs>>,
    > = std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

fn collect_refs_from_js(
    value: &V,
    depth: usize,
    out: &mut Vec<multicc_core::artifact_reference::Reference>,
) {
    if depth > 12 || out.len() >= multicc_core::artifact_reference::MAX_REFERENCES {
        return;
    }
    match value {
        V::String(text) => {
            let s = text.to_string_lossy();
            if !s.contains("/artifacts/") {
                return;
            }
            for reference in multicc_core::artifact_reference::references_in_text(&s) {
                if out.len() >= multicc_core::artifact_reference::MAX_REFERENCES {
                    break;
                }
                out.push(reference);
            }
        }
        V::Array(items) => {
            for item in items {
                collect_refs_from_js(item, depth + 1, out);
            }
        }
        V::Object(fields) => {
            for (_, item) in fields {
                collect_refs_from_js(item, depth + 1, out);
            }
        }
        _ => {}
    }
}

fn scan_task_artifact_refs(
    root: &Path,
    tasks: &multicc_core::task_store::TaskStore,
    task_id: &str,
    session_id: &str,
) -> Result<Vec<(multicc_core::artifact_reference::Reference, Option<i64>)>, String> {
    if check_id(session_id).is_err() {
        return Ok(Vec::new());
    }
    let path = chat_history_file::transcript_path(&root.join("chat_history"), session_id);
    let stamp = transcript_stamp(&path);
    let key = (session_id.to_owned(), task_id.to_owned());
    if let Some(stamp) = stamp {
        if let Ok(cache) = task_artifact_cache().lock() {
            if let Some(entry) = cache.get(&key) {
                if entry.stamp == Some(stamp) {
                    return Ok(entry.refs.clone());
                }
            }
        }
    }
    let mut extracted = Vec::new();
    let visit_result = chat_history_file::visit_transcript(&path, |mut row| {
        if js::truthy_opt(row.get("inherited")) || row.get("role") != Some(&V::from("assistant")) {
            return;
        }
        let mut refs = Vec::new();
        if let Some(content) = row.get("content") {
            collect_refs_from_js(content, 0, &mut refs);
        }
        if let Some(V::Array(tools)) = row.get("tools") {
            for tool in tools {
                if !js::truthy_opt(tool.get("is_error")) && !js::truthy_opt(tool.get("isError")) {
                    if let Some(result) = tool.get("result") {
                        collect_refs_from_js(result, 0, &mut refs);
                    }
                }
            }
        }
        if refs.is_empty() {
            return;
        }
        let _ = store::apply_shell_attribution(tasks, &mut row);
        let msg_task = store::text(&row, "taskId");
        if !msg_task.is_empty() && msg_task != task_id {
            return;
        }
        let ts = row
            .get("ts")
            .map(js::js_to_number)
            .filter(|n| n.is_finite() && *n > 0.0)
            .map(|n| n as i64);
        for reference in refs {
            extracted.push((reference, ts));
        }
    });
    if let Err(error) = visit_result {
        if error.kind() != std::io::ErrorKind::NotFound {
            return Err(format!("cannot read chat history: {error}"));
        }
    }
    if let Some(stamp) = stamp {
        if let Ok(mut cache) = task_artifact_cache().lock() {
            if cache.len() >= 128 && !cache.contains_key(&key) {
                cache.clear();
            }
            cache.insert(
                key,
                CachedTaskArtifactRefs {
                    stamp: Some(stamp),
                    refs: extracted.clone(),
                },
            );
        }
    }
    Ok(extracted)
}

fn task_artifacts(
    root: &Path,
    home: &Path,
    tasks: &multicc_core::task_store::TaskStore,
    request: &Value,
) -> Result<Value, String> {
    let task_id = request["taskId"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or("task_not_found")?;
    let mut task = tasks.delivery_record("task", task_id)?;
    let (board_task, _) = multicc_core::task_domain::repository::read_board_task(
        &root.join("task_board.json"),
        task_id,
    )?;
    if task.is_null() && board_task.is_null() {
        return Err("task_not_found".into());
    }
    if task.is_null() {
        let sid = board_task["chatSessionId"].as_str().unwrap_or_default();
        task = json!({
            "id": task_id,
            "title": board_task["title"],
            "sessionId": if sid.is_empty() { Value::Null } else { json!(sid) },
        });
    }
    let session_id = task["sessionId"]
        .as_str()
        .filter(|id| !id.is_empty())
        .or_else(|| {
            board_task["chatSessionId"]
                .as_str()
                .filter(|id| !id.is_empty())
        });
    let registry = crate::app::docs_memory_routes::load_docs_registry_arc(root)?;
    let mut rows: Vec<&Value> = Vec::new();
    let mut metadata: std::collections::HashMap<String, &Value> = std::collections::HashMap::new();
    let mut retained: std::collections::HashSet<String> = std::collections::HashSet::new();
    for row in registry.iter() {
        let url = row["url"].as_str().unwrap_or_default();
        if row["kind"] != "service" && url.starts_with("/artifacts/") {
            if let Some(reference) = multicc_core::artifact_reference::references_in_text(url)
                .into_iter()
                .next()
            {
                let rel = if reference.relative_path.is_empty() {
                    "index.html"
                } else {
                    reference.relative_path.as_str()
                };
                let normalized = format!("/artifacts/{}/{rel}", reference.artifact_id);
                if js::serde::truthy(&row["permanent"]) || js::serde::truthy(&row["retained"]) {
                    retained.insert(reference.artifact_id.clone());
                }
                metadata.insert(normalized, row);
            }
            rows.push(row);
        }
    }
    let mut by_url: std::collections::HashMap<String, Value> = std::collections::HashMap::new();
    let mut add_ref = |reference: &multicc_core::artifact_reference::Reference, ts: Option<i64>| {
        let rel = if reference.relative_path.is_empty() {
            "index.html"
        } else {
            reference.relative_path.as_str()
        };
        let url = format!("/artifacts/{}/{rel}", reference.artifact_id);
        let row = metadata.get(&url).copied();
        let created_at = row
            .and_then(|r| r.get("createdAt"))
            .filter(|v| js::serde::truthy(v))
            .cloned()
            .unwrap_or_else(|| match ts {
                Some(ms) if ms > 0 => {
                    let iso = multicc_core::docs_memory_routes::iso_time(ms);
                    if iso.is_empty() {
                        Value::Null
                    } else {
                        json!(iso)
                    }
                }
                _ => Value::Null,
            });
        let lower = url.to_ascii_lowercase();
        let default_kind = if lower.ends_with(".htm") || lower.ends_with(".html") {
            "page"
        } else {
            "file"
        };
        let item = json!({
            "registryId": row.and_then(|r| r.get("id")).cloned().unwrap_or(Value::Null),
            "pinned": row.is_some_and(|r| r["pinned"] == true),
            "permanent": row.is_some_and(|r| r["permanent"] == true),
            "retained": retained.contains(&reference.artifact_id),
            "url": row.and_then(|r| r.get("url")).filter(|v| js::serde::truthy(v)).cloned().unwrap_or_else(|| json!(url)),
            "artifactId": reference.artifact_id,
            "title": row.and_then(|r| r.get("title")).filter(|v| js::serde::truthy(v)).cloned().unwrap_or_else(|| {
                if reference.relative_path.is_empty() {
                    json!(reference.artifact_id)
                } else {
                    json!(reference.relative_path)
                }
            }),
            "kind": row.and_then(|r| r.get("kind")).filter(|v| js::serde::truthy(v)).cloned().unwrap_or_else(|| json!(default_kind)),
            "createdAt": created_at,
            "expired": !artifact_file_exists(root, home, &reference.artifact_id, rel),
        });
        let replace = match by_url.get(&url) {
            None => true,
            Some(prev) => {
                item["createdAt"].as_str().unwrap_or("") > prev["createdAt"].as_str().unwrap_or("")
            }
        };
        if replace {
            by_url.insert(url, item);
        }
    };
    if let Some(sid) = session_id {
        for (reference, ts) in scan_task_artifact_refs(root, tasks, task_id, sid)? {
            add_ref(&reference, ts);
        }
    }
    let dedicated = format!("task-{}", task_id.strip_prefix("tsk_").unwrap_or(task_id));
    let entry_session = session_id.unwrap_or_default();
    for row in &rows {
        let row_task = row["taskId"].as_str().unwrap_or_default();
        let legacy = row_task.is_empty()
            && entry_session == dedicated
            && row["sessionId"].as_str() == Some(entry_session);
        if row_task != task_id && !legacy {
            continue;
        }
        if let Some(url) = row["url"].as_str() {
            for reference in multicc_core::artifact_reference::references_in_text(url) {
                add_ref(&reference, None);
            }
        }
    }
    let mut items: Vec<Value> = by_url.into_values().collect();
    let rank = |v: &Value| -> u8 {
        if v["permanent"] == true {
            2
        } else if v["pinned"] == true {
            1
        } else {
            0
        }
    };
    items.sort_by(|a, b| {
        rank(b)
            .cmp(&rank(a))
            .then_with(|| {
                b["createdAt"]
                    .as_str()
                    .unwrap_or("")
                    .cmp(a["createdAt"].as_str().unwrap_or(""))
            })
            .then_with(|| {
                a["url"]
                    .as_str()
                    .unwrap_or("")
                    .cmp(b["url"].as_str().unwrap_or(""))
            })
    });
    Ok(json!({
        "taskId": task_id,
        "sessionId": session_id,
        "title": task["title"],
        "items": items,
    }))
}

pub(crate) async fn patch_task_state(
    app: &Arc<App>,
    id: &str,
    action: &str,
    request: &Value,
) -> Result<(), String> {
    let host = app.native_chat.clone();
    let scheduler = app.orchestration.clone();
    let sid = id.to_owned();
    let records = app.session_records()?;
    let mut patch = json!({});
    stamp_task_state(&mut patch, action, request);
    let committed = tokio::spawn(async move {
        let mut locked = lock_session(&host, &sid).await;
        check_pause(locked.live.as_deref(), None)?;
        if locked
            .live
            .as_ref()
            .is_some_and(|s| s.active.is_some() || s.shell_worker)
        {
            return Err("session is still active".into());
        }
        let sid_inner = sid.clone();
        let (prev_task_state, updated) = shell::blocking(move || {
            let key = JsString::from(sid_inner.as_str());
            let record = records
                .read(|tables| {
                    tables
                        .sessions
                        .get(&key)
                        .filter(|row| row.get("taskExecutionSlot") != Some(&V::Bool(true)))
                        .cloned()
                })?
                .ok_or("session not found")?;
            let prev_task_state = record
                .get("taskState")
                .map(js::to_serde)
                .unwrap_or(Value::Null);
            let mut category = patch.clone();
            category
                .as_object_mut()
                .expect("task-state patch")
                .retain(|key, _| matches!(key.as_str(), "classifyState" | "goalState" | "endedAt"));
            let result = super::question::transition(
                &scheduler,
                &sid_inner,
                &record,
                value(json!({"action":"patchFacts","categoryPatch":category})),
            )?;
            if result.result["ok"] != true {
                return Err("session work state update refused".into());
            }
            let updated = update_fields(&records, &sid_inner, |record| {
                let mut task_state = record
                    .get("taskState")
                    .cloned()
                    .filter(|state| matches!(state, V::Object(_)))
                    .unwrap_or_else(session_records::task_state_defaults);
                if let Some(fields) = patch.as_object() {
                    for (key, next) in fields {
                        quota_guard::set(&mut task_state, key, js::from_serde(next));
                    }
                }
                quota_guard::set(record, "taskState", task_state);
            })?;
            Ok((prev_task_state, updated))
        })
        .await?;
        if let Some(state) = locked.live.as_mut() {
            refresh_live(state, updated.clone(), None).await;
        }
        let next_task_state = updated
            .get("taskState")
            .map(js::to_serde)
            .unwrap_or(Value::Null);
        let dir_id = super::optional_text(&updated, "dirId");
        Ok::<_, String>((prev_task_state, next_task_state, updated, dir_id))
    })
    .await
    .map_err(|error| error.to_string())??;
    let (prev_task_state, next_task_state, updated, dir_id) = committed;
    let _ = crate::app::air_routes::native::refresh_after_write(app).await;
    crate::app::standalone_events::emit_task_state_changes(
        app,
        id,
        dir_id.as_deref(),
        Some(&prev_task_state),
        Some(&next_task_state),
    )
    .await;
    app.native_chat.publish(
        id,
        super::frames::task_state_payload_from_record(&updated),
        false,
    );
    Ok(())
}

/// Commit an asynchronous turn-end or manual `intent_classify` verdict under
/// the canonical `lock_session` lock discipline, checking all race/staleness
/// and manual-override guards before writing to `session_records` and
/// `orchestration.sqlite`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn apply_turn_classify_verdict(
    app: &App,
    id: &str,
    job_id: &str,
    triggered_at: f64,
    expected_turn_id: Option<&str>,
    expected_anchor_id: Option<&str>,
    verdict: multicc_core::turn_classify::TurnClassifyVerdict,
) -> Result<Option<crate::app::turn_classify::CommitOutcome>, String> {
    let host = app.native_chat.clone();
    let scheduler = app.orchestration.clone();
    let records = app.session_records()?;
    let sid = id.to_owned();
    let job_id = job_id.to_owned();
    let expected_turn_id = expected_turn_id.map(str::to_owned);
    let expected_anchor_id = expected_anchor_id.map(str::to_owned);

    let mut locked = lock_session(&host, &sid).await;
    if locked.live.as_deref().is_some_and(removed) {
        return Ok(None);
    }
    if locked
        .live
        .as_ref()
        .is_some_and(|s| s.active.is_some() || s.shell_worker)
    {
        return Ok(None);
    }
    // If a live session is loaded and we froze an anchor message ID, verify
    // no newer non-system message has been appended while Aux was running.
    if let (Some(expected_anchor), Some(live)) =
        (expected_anchor_id.as_deref(), locked.live.as_ref())
    {
        let msgs: Vec<Value> = live.stored.messages.iter().map(js::to_serde).collect();
        if let Some(current_anchor) = multicc_core::turn_classify::latest_anchor_message_id(&msgs) {
            if current_anchor != expected_anchor {
                return Ok(None);
            }
        }
    }

    let now = now_ms() as f64;
    let sid_inner = sid.clone();
    let commit = shell::blocking(move || {
        let key = JsString::from(sid_inner.as_str());
        let record = records
            .read(|tables| {
                tables
                    .sessions
                    .get(&key)
                    .filter(|row| row.get("taskExecutionSlot") != Some(&V::Bool(true)))
                    .cloned()
            })?
            .ok_or_else(|| "session not found".to_owned())?;

        let prev_task_state = record
            .get("taskState")
            .map(js::to_serde)
            .unwrap_or_else(|| json!({}));

        let cur_classify = prev_task_state["classifyState"]
            .as_str()
            .unwrap_or("")
            .trim()
            .to_owned();
        if cur_classify == "P" {
            return Ok(None);
        }
        if cur_classify == "E"
            && prev_task_state
                .get("cancelledAt")
                .and_then(Value::as_f64)
                .is_some_and(|n| n > 0.0)
        {
            return Ok(None);
        }
        if let Some(expected_turn) = expected_turn_id.as_deref() {
            if let Some(current_turn) = prev_task_state["userInputSignalTurnId"]
                .as_str()
                .filter(|s| !s.is_empty())
            {
                if current_turn != expected_turn {
                    return Ok(None);
                }
            }
        }

        // Preserve explicit user "Mark Achieved" stamped on this turn/task.
        let started_at = prev_task_state
            .get("startedAt")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let manual_at = prev_task_state
            .get("goalStateManualAt")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let manual_fence = if started_at > 0.0 {
            started_at
        } else {
            triggered_at
        };
        let manual_achieved = prev_task_state["goalState"].as_str() == Some("achieved")
            && manual_at > 0.0
            && manual_at >= manual_fence;

        let final_goal = if !verdict.goal.is_empty() {
            verdict.goal.clone()
        } else {
            prev_task_state["goal"]
                .as_str()
                .unwrap_or("")
                .trim()
                .to_owned()
        };
        let final_phase = verdict.phase.clone();
        let resolved_goal_state = if manual_achieved {
            Some("achieved".to_owned())
        } else {
            multicc_core::classify_vocab::resolve_goal_state_for(
                if cur_classify.is_empty() {
                    "D"
                } else {
                    cur_classify.as_str()
                },
                verdict.model_goal_state.as_deref(),
                &final_goal,
                final_phase.as_deref(),
            )
            .map(str::to_owned)
        };

        let effective_classify = if cur_classify.is_empty() {
            "D".to_owned()
        } else {
            cur_classify
        };

        let category = json!({
            "classifyState": effective_classify,
            "goalState": resolved_goal_state,
        });
        let transition = super::question::transition(
            &scheduler,
            &sid_inner,
            &record,
            value(json!({"action":"patchFacts","categoryPatch":category})),
        )?;
        if transition.result["ok"] != true {
            return Err("session work state update refused".into());
        }

        let cutoff = now - 604_800_000.0; // 7-day rolling window
        let history_entry = js::from_serde(&json!({
            "at": now,
            "goal": final_goal,
            "taskId": prev_task_state["taskId"],
            "phase": final_phase,
            "state": effective_classify,
            "goalState": resolved_goal_state,
            "error": effective_classify == "E",
            "evidence": "aux_intent_classify",
        }));

        let updated = update_fields(&records, &sid_inner, |record| {
            let mut ts = record
                .get("taskState")
                .cloned()
                .filter(|state| matches!(state, V::Object(_)))
                .unwrap_or_else(session_records::task_state_defaults);

            if !final_goal.is_empty() {
                quota_guard::set(&mut ts, "goal", V::from(final_goal.clone()));
                quota_guard::set(&mut ts, "lastSummary", V::from(final_goal.clone()));
                quota_guard::set(&mut ts, "lastSummaryAt", V::Number(now));
                quota_guard::set(record, "summary", V::from(final_goal.clone()));
            }
            if let Some(phase) = final_phase.clone() {
                quota_guard::set(&mut ts, "phase", V::from(phase));
            }
            quota_guard::set(
                &mut ts,
                "classifyState",
                V::from(effective_classify.clone()),
            );
            quota_guard::set(
                &mut ts,
                "goalState",
                resolved_goal_state.clone().map(V::from).unwrap_or(V::Null),
            );
            quota_guard::set(&mut ts, "auxRunId", V::from(job_id.clone()));
            quota_guard::set(&mut ts, "classifyUpdatedAt", V::Number(now));

            let mut kept: Vec<V> = ts
                .get("classifyHistory")
                .and_then(|value| match value {
                    V::Array(items) => Some(items.as_slice()),
                    _ => None,
                })
                .unwrap_or(&[])
                .iter()
                .filter(|item| {
                    let at = item.get("at").and_then(|v| match v {
                        V::Number(n) => Some(*n),
                        _ => None,
                    });
                    session_records::keep_history_entry(at, cutoff)
                })
                .cloned()
                .collect();
            kept.push(history_entry.clone());
            quota_guard::set(&mut ts, "classifyHistory", V::Array(kept));
            quota_guard::set(record, "taskState", ts);
        })?;

        let next_task_state = updated
            .get("taskState")
            .map(js::to_serde)
            .unwrap_or(Value::Null);
        let dir_id = super::optional_text(&updated, "dirId");
        let task_id = super::optional_text(&updated, "taskBoundTaskId").or_else(|| {
            next_task_state["taskId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        });
        Ok(Some(crate::app::turn_classify::CommitOutcome {
            prev_task_state,
            next_task_state,
            updated_record: updated,
            dir_id,
            task_id,
            goal: final_goal,
            topic: verdict.topic.clone(),
            committed_at: now,
        }))
    })
    .await?;

    if let (Some(outcome), Some(state)) = (&commit, locked.live.as_mut()) {
        refresh_live(state, outcome.updated_record.clone(), None).await;
    }
    Ok(commit)
}

pub(crate) async fn release_cli_account_references(
    app: &App,
    cli: &str,
    account: &str,
) -> Result<usize, String> {
    let account = js::js_trim(account);
    if account.is_empty() {
        return Err("invalid account id".into());
    }
    let cli_owned = cli.to_owned();
    let host = app.native_chat.clone();
    let records = app.session_records()?;
    let account = V::from(account);
    tokio::spawn(async move {
        // Multi-session writes acquire live locks in ID order. First-open
        // publication shares the records mutex, so recheck the cells after
        // acquiring it and retry if an affected chat connected meanwhile.
        let affected = {
            let records = records.clone();
            let cli_key = cli_owned.clone();
            let account = account.clone();
            shell::blocking(move || {
                records.read(|tables| cli_account_sessions(tables, &cli_key, &account))
            })
            .await?
        };
        let (live, _records) = loop {
            let mut live = Vec::new();
            for id in &affected {
                let state = loaded(&host, id).await;
                let guard = match &state {
                    Some(state) => Some(state.clone().lock_owned().await),
                    None => None,
                };
                live.push((id, state, guard));
            }
            let records = host.records.lock().await;
            let mut changed = false;
            for (id, state, _) in &live {
                let current = loaded(&host, id).await;
                if match (state, current) {
                    (None, None) => false,
                    (Some(state), Some(current)) => !Arc::ptr_eq(state, &current),
                    _ => true,
                } {
                    changed = true;
                    break;
                }
            }
            if !changed {
                break (live, records);
            }
        };
        for (_, _, state) in &live {
            check_pause(state.as_deref(), None)?;
        }
        let targets = affected.clone();
        let cli_key = cli_owned.clone();
        let op_name = format!("http.{cli_owned}-account-delete");
        let committed = shell::blocking(move || {
            let keys: Vec<_> = targets
                .iter()
                .map(|id| JsString::from(id.as_str()))
                .collect();
            transact_sessions(&records, &op_name, &keys, |tables| {
                if cli_account_sessions(tables, &cli_key, &account) != targets {
                    return Err("SESSION_REVISION_CONFLICT".into());
                }
                let mut changes = std::collections::HashMap::new();
                for id in targets {
                    let row = tables
                        .sessions
                        .get_mut(&JsString::from(id.as_str()))
                        .ok_or("session not found")?;
                    if let Some(V::Object(mut accounts)) = row.get("cliAccounts").cloned() {
                        accounts.retain(|(lane, _)| lane != cli_key.as_str());
                        if accounts.is_empty() {
                            if let V::Object(fields) = row {
                                fields.retain(|(key, _)| key != "cliAccounts");
                            }
                        } else {
                            quota_guard::set(row, "cliAccounts", V::Object(accounts));
                        }
                        if matches!(cli_key.as_str(), "agy" | "codebuddy") {
                            if store::cli(row) == cli_key {
                                quota_guard::set(row, "cliSessionId", V::Null);
                                quota_guard::set(row, "_streamSessionId", V::Null);
                                quota_guard::set(row, "nativePromptLedger", V::Null);
                            }
                            if let Some(mut states) = row.get("cliStates").cloned() {
                                if let Some(mut lane_state) = states.get(&cli_key).cloned() {
                                    if matches!(lane_state, V::Object(_)) {
                                        quota_guard::set(&mut lane_state, "cliSessionId", V::Null);
                                        quota_guard::set(
                                            &mut lane_state,
                                            "streamSessionId",
                                            V::Null,
                                        );
                                        quota_guard::set(&mut states, &cli_key, lane_state);
                                        quota_guard::set(row, "cliStates", states);
                                    }
                                }
                            }
                        }
                        changes.insert(id, row.clone());
                    }
                }
                Ok(changes)
            })
        })
        .await?;
        let released = committed.len();
        for (id, _, state) in live {
            if let (Some(mut state), Some(row)) = (state, committed.get(id)) {
                refresh_live(&mut state, row.clone(), None).await;
                host.publish(
                    id,
                    value(json!({"type":"session_configuration_applied","sessionId":id})),
                    false,
                );
            }
        }
        Ok(released)
    })
    .await
    .map_err(|error| error.to_string())?
}

fn cli_account_sessions(tables: &RecordTables, cli: &str, account: &V) -> Vec<String> {
    let mut ids: Vec<_> = tables
        .sessions
        .values()
        .filter(|row| row.get("cliAccounts").and_then(|map| map.get(cli)) == Some(account))
        .map(|row| store::text(row, "id"))
        .collect();
    ids.sort_unstable();
    ids
}

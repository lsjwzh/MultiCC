use crate::{
    durable_state::{self, LoadFailure, SessionsLock, Store, DEFAULT_BACKUPS},
    js::{self, JsString, JsValue as V},
    state_file::{self, WriteFailure, WriteStage},
    state_tx::{self, JournalEntry, JournalFile, ReplayReport},
};
use indexmap::IndexMap;
use std::{
    fmt, fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, OnceLock, Weak},
};

mod migration;
mod task_state;
#[cfg(test)]
mod tests;
pub use task_state::TaskStateChange;

/// Ordered rows keyed by their persisted `id`. Replacing a row keeps its
/// position, matching the on-disk order of the original session Map.
/// Snapshots share the index until the first edit, then only edited rows
/// detach. This also keeps rejected transactions isolated from live readers.
#[derive(Clone, Debug, Default)]
pub struct RecordTable(Arc<Rows>);

#[derive(Debug, Default)]
struct Rows {
    map: IndexMap<JsString, Arc<V>>,
    background: OnceLock<BackgroundRows>,
    counts: OnceLock<std::collections::HashMap<String, serde_json::Value>>,
}

impl Clone for Rows {
    fn clone(&self) -> Self {
        // Arc::make_mut is about to invalidate derived data.
        Self {
            map: self.map.clone(),
            ..Self::default()
        }
    }
}

/// A weak revision marker lets background readers reuse projections without
/// retaining the old table. Arc::make_mut detaches weak pointers on edit.
#[derive(Default)]
pub struct RecordRevision(Weak<Rows>);

impl RecordRevision {
    pub fn matches(&self, table: &RecordTable) -> bool {
        self.0.as_ptr() == Arc::as_ptr(&table.0)
    }

    pub fn ptr_eq(&self, other: &Self) -> bool {
        self.0.as_ptr() == other.0.as_ptr()
    }
}

impl PartialEq for RecordRevision {
    fn eq(&self, other: &Self) -> bool {
        self.ptr_eq(other)
    }
}

impl Clone for RecordRevision {
    fn clone(&self) -> Self {
        Self(Weak::clone(&self.0))
    }
}

#[derive(Debug, Default)]
struct BackgroundRows {
    automation: Vec<usize>,
    processing: Vec<usize>,
    worktrees: Vec<usize>,
    supervised: bool,
    triggers: bool,
}

pub fn is_record_marked_processing(record: &V) -> bool {
    let running =
        |row: &V| matches!(row.get("runState"), Some(V::String(state)) if state == "running");
    if record.get("processing") == Some(&V::Bool(true)) || running(record) {
        return true;
    }
    record.get("taskState").is_some_and(|task| {
        running(task)
            || (matches!(task.get("classifyState"), Some(V::String(state)) if state == "P")
                && matches!(
                    task.get("cancelledAt"),
                    None | Some(V::Null | V::Undefined | V::Bool(false))
                ))
    })
}

impl RecordTable {
    fn from_payload(payload: Option<V>) -> Result<Self, String> {
        let mut table = Self::default();
        if let Some(payload) = payload {
            let V::Array(rows) = payload else {
                return Err("STATE_CORRUPTED: record table payload must be an array".into());
            };
            for row in rows {
                table.insert(row)?;
            }
        }
        Ok(table)
    }

    pub fn get(&self, id: &JsString) -> Option<&V> {
        self.0.map.get(id).map(Arc::as_ref)
    }

    // Every mutation, including in-place edits, invalidates the row positions
    // on this branch only. Snapshots keep their own immutable index.
    fn edit(&mut self) -> &mut IndexMap<JsString, Arc<V>> {
        let rows = Arc::make_mut(&mut self.0);
        rows.background.take();
        rows.counts.take();
        &mut rows.map
    }

    pub fn get_mut(&mut self, id: &JsString) -> Option<&mut V> {
        self.edit().get_mut(id).map(Arc::make_mut)
    }

    pub fn insert(&mut self, row: V) -> Result<Option<V>, String> {
        let id = record_id(&row)?;
        Ok(self
            .edit()
            .insert(id, Arc::new(row))
            .map(Arc::unwrap_or_clone))
    }

    pub fn remove(&mut self, id: &JsString) -> Option<V> {
        self.edit().shift_remove(id).map(Arc::unwrap_or_clone)
    }

    pub fn len(&self) -> usize {
        self.0.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.map.is_empty()
    }

    pub fn values(&self) -> impl Iterator<Item = &V> {
        self.0.map.values().map(Arc::as_ref)
    }

    pub fn revision(&self) -> RecordRevision {
        RecordRevision(Arc::downgrade(&self.0))
    }

    fn background(&self) -> &BackgroundRows {
        self.0.background.get_or_init(|| {
            let mut index = BackgroundRows::default();
            for (i, row) in self.values().enumerate() {
                let triggers = matches!(row.get("triggers"), Some(V::Array(items)) if !items.is_empty());
                let supervised = matches!(row.get("unattended").and_then(|state| state.get("status")),
                    Some(V::String(status)) if status == "active");
                if triggers || supervised {
                    index.automation.push(i);
                    index.supervised |= supervised;
                    index.triggers |= triggers;
                }
                if is_record_marked_processing(row) {
                    index.processing.push(i);
                }
                if matches!(row.get("worktreePath"),Some(V::String(_))) ||
                    matches!(row.get("retiredWorktrees"), Some(V::Array(items)) if !items.is_empty()) {
                    index.worktrees.push(i);
                }
            }
            index
        })
    }

    pub fn automation_candidates(&self) -> impl Iterator<Item = &V> {
        self.background()
            .automation
            .iter()
            .map(|&i| self.0.map[i].as_ref())
    }

    pub fn processing_candidates(&self) -> impl Iterator<Item = &V> {
        self.background()
            .processing
            .iter()
            .map(|&i| self.0.map[i].as_ref())
    }

    pub fn worktree_candidates(&self) -> impl Iterator<Item = &V> {
        self.background()
            .worktrees
            .iter()
            .map(|&i| self.0.map[i].as_ref())
    }

    pub fn directory_counts(&self, id: &str) -> serde_json::Value {
        let counts = self
            .0
            .counts
            .get_or_init(|| crate::directory_routes::counts_by_directory(self.values()));
        counts
            .get(id)
            .cloned()
            .unwrap_or_else(|| crate::directory_routes::counts_for(&[]))
    }

    fn values_mut(&mut self) -> impl Iterator<Item = &mut V> {
        self.edit().values_mut().map(Arc::make_mut)
    }

    fn same_ordered_rows(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
            || (self.len() == other.len()
                && self.0.map.iter().zip(other.0.map.iter()).all(
                    |((key, row), (other_key, other_row))| {
                        key == other_key && (Arc::ptr_eq(row, other_row) || row == other_row)
                    },
                ))
    }

    fn validate_ids(&self) -> Result<(), String> {
        for (id, row) in self.0.map.iter() {
            if id != &record_id(row)? {
                return Err("STATE_WRITE_FAILED: record id changed in place".into());
            }
        }
        Ok(())
    }

    fn prepare(&self) -> Result<(String, Self), String> {
        let compact = js::json::stringify_array(self.values());
        let parsed =
            js::json_parse(&compact).map_err(|_| "STATE_WRITE_FAILED: invalid record payload")?;
        let canonical = Self::from_payload(Some(parsed))?;
        // Callers may edit records in place. A change to the id must update
        // membership explicitly, including its insertion position.
        if self.0.map.keys().ne(canonical.0.map.keys()) {
            return Err("STATE_WRITE_FAILED: record id changed in place".into());
        }
        Ok((compact, canonical))
    }
}

fn record_id(value: &V) -> Result<JsString, String> {
    if !matches!(value, V::Object(_)) {
        return Err("STATE_CORRUPTED: invalid record row".into());
    }
    Ok(js::js_to_string(value.get("id").unwrap_or(&V::Undefined)))
}

fn put(fields: &mut Vec<(JsString, V)>, name: impl Into<JsString>, value: V) {
    let name = name.into();
    if let Some((_, old)) = fields.iter_mut().find(|(key, _)| *key == name) {
        *old = value;
    } else {
        fields.push((name, value));
    }
}

#[derive(Clone, Debug, Default)]
pub struct RecordTables {
    pub directories: RecordTable,
    pub sessions: RecordTable,
}

impl RecordTables {
    pub fn list_by_dir<'a>(&'a self, directory: &'a V) -> impl Iterator<Item = &'a V> {
        self.sessions
            .values()
            .filter(move |row| row.get("dirId").unwrap_or(&V::Undefined) == directory)
    }
}

#[derive(Default)]
pub struct BootReport {
    pub journal: ReplayReport,
    pub directories_recovered_from: Option<PathBuf>,
    pub sessions_recovered_from: Option<PathBuf>,
    /// Apply the normal directory-registration flow for a new installation.
    pub needs_default_directory: bool,
    pub migrated_sessions: bool,
    /// Set by explicit recovery when a deferred update lost its original base.
    pub discarded_staged_sessions: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum MutationError {
    /// The domain rejected the update. The working copy was discarded.
    Rejected(String),
    /// The update did not commit. Existing staged changes remain available.
    NotCommitted(String),
    /// The disk state changed or could not be verified before this write.
    /// Recover and re-evaluate the operation against the loaded state.
    RefreshRequired(String),
    /// The journal or replacement may be durable. Recover and inspect the
    /// result before deciding whether the domain operation should be retried.
    CommitUncertain(String),
    /// An earlier update is awaiting recovery. This mutation did not run.
    RecoveryRequired,
    /// A panic poisoned the owner mutex. The runtime must reopen the store.
    Poisoned,
}

impl fmt::Display for MutationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rejected(message)
            | Self::NotCommitted(message)
            | Self::RefreshRequired(message)
            | Self::CommitUncertain(message) => f.write_str(message),
            Self::RecoveryRequired => f.write_str("STATE_OWNER_RECOVERY_REQUIRED"),
            Self::Poisoned => f.write_str("STATE_OWNER_LOCK_POISONED"),
        }
    }
}

impl std::error::Error for MutationError {}

struct Paths {
    root: PathBuf,
    directories: Store,
    sessions: Store,
    journal: PathBuf,
}

impl Paths {
    fn new(root: PathBuf) -> Self {
        Self {
            directories: Store::new(root.join("directories.json"), "directories"),
            sessions: Store::new(root.join("sessions.json"), "sessions"),
            journal: root.join(".journal"),
            root,
        }
    }

    // The order is shared by startup, regular writes and recovery.
    fn lock(&self) -> Result<(SessionsLock, SessionsLock), String> {
        Ok((
            durable_state::sessions_lock(&self.directories.file)?,
            durable_state::sessions_lock(&self.sessions.file)?,
        ))
    }
}

struct Current {
    committed: RecordTables,
    staged: Option<RecordTables>,
    needs_recovery: bool,
}

/// One persistent owner per data root. Share a single `Arc<SessionRecords>`
/// across domains. The owner holds an OS lock for its lifetime and orders
/// complete reads and writes with one mutex. Writes take the directory and
/// session file locks in that order under the mutex.
///
/// Closures execute under the mutex. Use the supplied tables inside them;
/// run file I/O entry points on a blocking worker and send events afterwards.
/// Online sessions, transports and broadcasting belong to the caller.
pub struct SessionRecords {
    paths: Paths,
    current: Mutex<Current>,
    changes: tokio::sync::Notify,
    boot: BootReport,
    _ownership: SessionsLock,
}

impl SessionRecords {
    pub fn open(root: &Path) -> Result<Self, String> {
        let ownership = durable_state::sessions_lock(&root.join(".session-record-owner"))?;
        let root = fs::canonicalize(root)
            .map_err(|error| format!("STATE_READ_FAILED: data root: {error}"))?;
        let paths = Paths::new(root);
        let (committed, boot) = {
            let _guards = paths.lock()?;
            load_tables(&paths)?
        };
        Ok(Self {
            paths,
            changes: tokio::sync::Notify::new(),
            current: Mutex::new(Current {
                committed,
                staged: None,
                needs_recovery: false,
            }),
            boot,
            _ownership: ownership,
        })
    }

    pub fn boot_report(&self) -> &BootReport {
        &self.boot
    }

    pub fn read<T>(&self, access: impl FnOnce(&RecordTables) -> T) -> Result<T, String> {
        let current = self.ready().map_err(|error| error.to_string())?;
        Ok(access(
            current.staged.as_ref().unwrap_or(&current.committed),
        ))
    }

    /// Create the future before checking the empty hint. notify_waiters
    /// reaches already-created futures even when they have not yet been polled.
    pub fn changed(&self) -> impl std::future::Future<Output = ()> + '_ {
        self.changes.notified()
    }

    // Only skip a tick on a known-empty committed or staged revision.
    // Contention, an unseen edit or a recovery error takes the normal path
    // on a blocking worker. Never build the index on a Tokio runtime thread.
    fn known_empty(&self, empty: impl FnOnce(&BackgroundRows) -> bool) -> bool {
        let Ok(current) = self.current.try_lock() else {
            return false;
        };
        let tables = current.staged.as_ref().unwrap_or(&current.committed);
        !current.needs_recovery && tables.sessions.0.background.get().is_some_and(empty)
    }

    pub fn no_supervised_sessions(&self) -> bool {
        self.known_empty(|index| !index.supervised)
    }

    pub fn no_session_triggers(&self) -> bool {
        self.known_empty(|index| !index.triggers)
    }

    /// One consistent copy of both tables, including any accepted staged
    /// session updates. The caller can use it after the mutex is released.
    pub fn snapshot(&self) -> Result<RecordTables, String> {
        self.read(RecordTables::clone)
    }

    pub fn session(&self, id: &JsString) -> Result<Option<V>, String> {
        self.read(|tables| tables.sessions.get(id).cloned())
    }

    pub fn directory(&self, id: &JsString) -> Result<Option<V>, String> {
        self.read(|tables| tables.directories.get(id).cloned())
    }

    /// String error adapter for existing Rust domains.
    pub fn mutate<T>(
        &self,
        kind: &str,
        apply: impl FnOnce(&mut RecordTables) -> Result<T, String>,
    ) -> Result<T, String> {
        self.transact(kind, apply)
            .map_err(|error| error.to_string())
    }

    /// Apply and persist an update before publishing it. A closure error
    /// discards this update, including any change to the other table.
    pub fn transact<T>(
        &self,
        kind: &str,
        apply: impl FnOnce(&mut RecordTables) -> Result<T, String>,
    ) -> Result<T, MutationError> {
        let mut current = self.ready()?;
        let mut next = current
            .staged
            .as_ref()
            .unwrap_or(&current.committed)
            .clone();
        let result = apply(&mut next).map_err(MutationError::Rejected)?;
        self.commit(&mut current, kind, next)?;
        Ok(result)
    }

    /// Publish a memory-only session update, e.g. task state set with save=false.
    /// Flush it on the next durable mutation or the domain's retry timer.
    pub fn stage<T>(
        &self,
        apply: impl FnOnce(&mut RecordTable) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut current = self.ready().map_err(|error| error.to_string())?;
        let result = stage_sessions(&mut current, apply)?;
        self.changes.notify_waiters();
        Ok(result)
    }

    /// Keep a session update in memory if it cannot be saved. The inner result
    /// reports durability separately from the accepted mutation and provides
    /// the error to the domain that owns notifications and retry scheduling.
    pub fn best_effort<T>(
        &self,
        source: &str,
        apply: impl FnOnce(&mut RecordTable) -> Result<T, String>,
    ) -> Result<(T, Result<(), String>), String> {
        let mut current = self.ready().map_err(|error| error.to_string())?;
        let result = stage_sessions(&mut current, apply)?;
        let saved = self
            .flush_locked(&mut current, source)
            .map_err(|error| error.to_string());
        // The staged update is visible even if persistence failed or
        // reverted the last pending change without a commit.
        self.changes.notify_waiters();
        Ok((result, saved))
    }

    pub fn is_dirty(&self) -> Result<bool, String> {
        Ok(self
            .lock()
            .map_err(|error| error.to_string())?
            .staged
            .is_some())
    }

    pub fn flush(&self, source: &str) -> Result<(), String> {
        let mut current = self.ready().map_err(|error| error.to_string())?;
        self.flush_locked(&mut current, source)
            .map_err(|error| error.to_string())
    }

    fn flush_locked(&self, current: &mut Current, source: &str) -> Result<(), MutationError> {
        if let Some(next) = current.staged.clone() {
            self.commit(current, source, next)?;
        }
        Ok(())
    }

    /// Finish an interrupted disk write and reload both tables. Keep a
    /// deferred session update only if its original base still matches disk.
    pub fn recover(&self) -> Result<BootReport, String> {
        let mut current = self.lock().map_err(|error| error.to_string())?;
        let _guards = self.paths.lock()?;
        current.needs_recovery = true;
        state_file::sync_parent(&self.paths.sessions.file)
            .map_err(|error| format!("STATE_RECOVERY_FAILED: {error}"))?;
        if self.paths.journal.is_dir() {
            state_file::sync_parent(&self.paths.journal.join("journal"))
                .map_err(|error| format!("STATE_RECOVERY_FAILED: {error}"))?;
        }
        let (committed, mut report) = load_tables(&self.paths)?;
        if let Some(mut staged) = current.staged.take() {
            if staged.sessions.same_ordered_rows(&committed.sessions) {
                // The uncertain commit included the deferred sessions.
            } else if current
                .committed
                .sessions
                .same_ordered_rows(&committed.sessions)
            {
                staged.directories = committed.directories.clone();
                current.staged = Some(staged);
            } else {
                report.discarded_staged_sessions = true;
            }
        }
        current.committed = committed;
        current.needs_recovery = false;
        self.changes.notify_waiters();
        Ok(report)
    }

    fn lock(&self) -> Result<MutexGuard<'_, Current>, MutationError> {
        self.current.lock().map_err(|_| MutationError::Poisoned)
    }

    fn ready(&self) -> Result<MutexGuard<'_, Current>, MutationError> {
        let current = self.lock()?;
        if current.needs_recovery {
            return Err(MutationError::RecoveryRequired);
        }
        Ok(current)
    }

    fn commit(
        &self,
        current: &mut Current,
        kind: &str,
        mut next: RecordTables,
    ) -> Result<(), MutationError> {
        let mut files = Vec::with_capacity(2);
        for (store, committed, pending) in [
            (
                &self.paths.directories,
                &current.committed.directories,
                &mut next.directories,
            ),
            (
                &self.paths.sessions,
                &current.committed.sessions,
                &mut next.sessions,
            ),
        ] {
            if !committed.same_ordered_rows(pending) {
                let (payload, canonical) =
                    pending.prepare().map_err(MutationError::NotCommitted)?;
                files.push(journal_file(store, payload));
                *pending = canonical;
            }
        }
        if !files.is_empty() {
            let _guards = self.paths.lock().map_err(MutationError::NotCommitted)?;
            if let Err(error) = check_disk(&self.paths, &current.committed) {
                current.needs_recovery = true;
                return Err(MutationError::RefreshRequired(error));
            }
            if let Err(failure) = persist(&self.paths, kind, files) {
                current.needs_recovery = failure.recovery_required;
                return Err(if failure.recovery_required {
                    MutationError::CommitUncertain(failure.message)
                } else {
                    MutationError::NotCommitted(failure.message)
                });
            }
        }
        current.committed = next;
        current.staged = None;
        self.changes.notify_waiters();
        Ok(())
    }
}

fn stage_sessions<T>(
    current: &mut Current,
    apply: impl FnOnce(&mut RecordTable) -> Result<T, String>,
) -> Result<T, String> {
    let mut next = current
        .staged
        .as_ref()
        .unwrap_or(&current.committed)
        .clone();
    let result = apply(&mut next.sessions)?;
    next.sessions.validate_ids()?;
    current.staged =
        (!next.sessions.same_ordered_rows(&current.committed.sessions)).then_some(next);
    Ok(result)
}

fn check_disk(paths: &Paths, committed: &RecordTables) -> Result<(), String> {
    for (store, expected) in [
        (&paths.directories, &committed.directories),
        (&paths.sessions, &committed.sessions),
    ] {
        let disk = store.load().map_err(|error| error.code())?;
        let table = RecordTable::from_payload(disk.map(|doc| doc.data))?;
        if !expected.same_ordered_rows(&table) {
            return Err(format!(
                "STATE_WRITE_CONFLICT: {} table changed on disk",
                store.kind
            ));
        }
    }
    Ok(())
}

fn journal_file(store: &Store, payload: String) -> JournalFile {
    JournalFile {
        path: store.file.clone(),
        kind: store.kind.clone(),
        version: store.schema_version,
        rotate: store.rotate,
        payload: Some(payload),
    }
}

struct PersistFailure {
    message: String,
    recovery_required: bool,
}

fn persist(paths: &Paths, kind: &str, files: Vec<JournalFile>) -> Result<(), PersistFailure> {
    if let [file] = files.as_slice() {
        return apply_file(file).map_err(|failure| PersistFailure {
            recovery_required: matches!(
                failure.stage,
                WriteStage::ChmodTarget | WriteStage::OpenDirectory | WriteStage::FsyncDirectory
            ),
            message: write_error(failure),
        });
    }
    let entry = JournalEntry {
        id: state_tx::new_tx_id().map_err(|message| PersistFailure {
            message,
            recovery_required: false,
        })?,
        kind: kind.to_owned(),
        ts: js::number_to_string(state_tx::now_millis()),
        files,
    };
    let journal =
        state_tx::write_journal(&paths.journal, &entry).map_err(|message| PersistFailure {
            message,
            recovery_required: !matches!(
                state_tx::journal_file(&paths.journal, &entry.id).try_exists(),
                Ok(false)
            ),
        })?;
    let recovery_required = |message| PersistFailure {
        message,
        recovery_required: true,
    };
    for file in &entry.files {
        apply_file(file)
            .map_err(write_error)
            .map_err(recovery_required)?;
    }
    state_tx::finish_journal(&journal).map_err(recovery_required)
}

fn write_error(failure: WriteFailure) -> String {
    format!("STATE_WRITE_FAILED: {:?}: {}", failure.stage, failure.error)
}

fn apply_file(file: &JournalFile) -> Result<(), WriteFailure> {
    durable_state::write_compact_unlocked(
        &file.path,
        &file.kind,
        file.version,
        file.rotate,
        file.payload.as_deref(),
    )
}

fn read_table(store: &Store) -> Result<(RecordTable, bool, Option<PathBuf>), String> {
    let loaded = store
        .load_or_recover()
        .map_err(|error| format!("{} ({})", error.code(), store.kind))?;
    let present = loaded.is_some();
    let (payload, recovered) =
        loaded.map_or((None, None), |doc| (Some(doc.data), doc.recovered_from));
    Ok((RecordTable::from_payload(payload)?, present, recovered))
}

fn load_tables(paths: &Paths) -> Result<(RecordTables, BootReport), String> {
    let journal = replay(paths)?;
    let (mut sessions, _, sessions_recovered_from) = read_table(&paths.sessions)?;
    let (mut directories, dirs_present, directories_recovered_from) =
        read_table(&paths.directories)?;
    for (store, backup) in [
        (&paths.sessions, &sessions_recovered_from),
        (&paths.directories, &directories_recovered_from),
    ] {
        if let Some(backup) = backup {
            let body =
                fs::read(backup).map_err(|error| format!("STATE_RECOVERY_FAILED: {error}"))?;
            // Keep the usable backup and its schema. A normal rotation here
            // would replace bak1 with the damaged primary.
            state_file::write_bytes_atomic(
                &store.file,
                &body,
                state_file::FILE_MODE,
                state_file::DIR_MODE,
            )
            .map_err(|error| format!("STATE_RECOVERY_FAILED: {error}"))?;
        }
    }
    let migrated_sessions = migration::migrate(paths, &mut directories, &mut sessions)?;
    let needs_default_directory =
        !dirs_present && directories.is_empty() && sessions.values().all(migration::is_aux);
    Ok((
        RecordTables {
            directories,
            sessions,
        },
        BootReport {
            journal,
            directories_recovered_from,
            sessions_recovered_from,
            needs_default_directory,
            migrated_sessions,
            discarded_staged_sessions: false,
        },
    ))
}

// Legacy journals use absolute paths and contain full table snapshots. Only
// records in this data root may be replayed by this owner.
fn replay(paths: &Paths) -> Result<ReplayReport, String> {
    let entries = match fs::read_dir(&paths.journal) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(ReplayReport::default()),
        Err(error) => return Err(format!("STATE_REPLAY_FAILED: {error}")),
    };
    let mut pending = Vec::new();
    let mut report = ReplayReport::default();
    for entry in entries {
        let entry = entry.map_err(|error| format!("STATE_REPLAY_FAILED: {error}"))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !state_tx::is_journal_name(&name) {
            continue;
        }
        let path = entry.path();
        let journal = match durable_state::read_document(&path, false) {
            Ok(Some(doc)) => {
                state_tx::decode(&doc.data).and_then(|entry| validate_entry(paths, entry))
            }
            Ok(None) => continue,
            Err(error @ LoadFailure::Unreadable { .. }) => {
                return Err(format!("STATE_REPLAY_FAILED: {name}: {}", error.code()));
            }
            Err(error) => Err(error.code().into()),
        };
        match journal {
            Ok(journal) => pending.push((name, path, journal)),
            Err(error) => {
                state_tx::quarantine(&path)?;
                report.skipped += 1;
                report
                    .messages
                    .push(format!("[state-tx] quarantined {name}: {error}"));
            }
        }
    }
    let timestamp = |entry: &JournalEntry| entry.ts.parse::<f64>().unwrap_or_default();
    pending.sort_by(|(a, _, first), (b, _, second)| {
        timestamp(first)
            .total_cmp(&timestamp(second))
            .then_with(|| a.cmp(b))
    });
    for (name, path, entry) in pending {
        for file in &entry.files {
            let current = durable_state::read_document(&file.path, false)
                .ok()
                .flatten();
            let already_applied = current.is_some_and(|doc| {
                doc.envelope.get("kind") == Some(&V::from(file.kind.as_str()))
                    && doc.envelope.get("version") == Some(&V::Number(f64::from(file.version)))
                    && js::json_stringify(&doc.data) == file.payload
            });
            if already_applied {
                state_file::sync_parent(&file.path)
                    .map_err(|error| format!("STATE_REPLAY_FAILED: {error}"))?;
            } else {
                apply_file(file).map_err(write_error)?;
            }
        }
        state_tx::finish_journal(&path)?;
        report.replayed += 1;
        report
            .messages
            .push(format!("[state-tx] replayed journal {name}"));
    }
    Ok(report)
}

fn validate_entry(paths: &Paths, mut entry: JournalEntry) -> Result<JournalEntry, String> {
    let mut seen = [false; 2];
    if entry.files.is_empty() {
        return Err("STATE_JOURNAL_INVALID: empty journal".into());
    }
    for file in &mut entry.files {
        let (index, store) = match file.path.file_name().and_then(|name| name.to_str()) {
            Some("directories.json") => (0, &paths.directories),
            Some("sessions.json") => (1, &paths.sessions),
            _ => return Err("STATE_JOURNAL_INVALID: unknown target".into()),
        };
        let in_root = file
            .path
            .parent()
            .and_then(|parent| fs::canonicalize(parent).ok())
            .is_some_and(|root| root == paths.root);
        if !in_root || seen[index] {
            return Err("STATE_JOURNAL_INVALID: invalid or duplicate target".into());
        }
        let payload = file
            .payload
            .as_deref()
            .and_then(|body| js::json_parse(body).ok());
        if payload.is_none() || RecordTable::from_payload(payload).is_err() {
            return Err("STATE_JOURNAL_INVALID: invalid record table".into());
        }
        seen[index] = true;
        file.path.clone_from(&store.file);
        file.kind.clone_from(&store.kind);
        file.rotate = file.rotate.min(DEFAULT_BACKUPS);
    }
    Ok(entry)
}
